//! A SQL session that reopens its connection when the server or the network
//! drops it, so open tabs keep working without a full disconnect.

use std::sync::{
    Arc, Mutex, PoisonError,
    atomic::{AtomicU64, Ordering},
};

use async_trait::async_trait;
use futures_util::future::BoxFuture;

use super::{
    Browse, Dialect, NamedType, Outcome, ReferencingKey, Result, SqlDriver, SqlError, Statement,
    TableDetails, TableInfo, TableRef, query::CatalogTable,
};
use crate::model::{Filter, ResultSet};

/// Opens a fresh session the same way the first one was opened.
pub type Connector =
    Box<dyn Fn() -> BoxFuture<'static, Result<Arc<dyn SqlDriver>>> + Send + Sync + 'static>;

/// Wraps one session and replaces it with a fresh one when its connection
/// is gone.
///
/// - Reads (catalog, browse, count) that fail because the connection
///   dropped run again once on the new session.
/// - Before SQL that the user wrote and before saving edits, the session is
///   pinged, and a dead one is replaced first. That way a statement never
///   goes to a connection that is already gone.
/// - When the connection drops while such a call runs, the session is
///   replaced but the call is not run again, because it may have taken
///   effect. Only a single read-only statement (`SELECT`, `SHOW`, …) runs
///   again.
/// - The schema chosen with [`SqlDriver::use_schema`] is chosen again on the
///   new session. Anything else the old session held (`SET`, temporary
///   tables, an open transaction) is gone; [`Self::reconnects`] counts the
///   replacements so a view can say so.
pub struct ReconnectingDriver {
    dialect: Dialect,
    current: Mutex<Arc<dyn SqlDriver>>,
    connector: Connector,
    focus: Mutex<Option<String>>,
    reconnects: AtomicU64,
    /// One replacement at a time; callers that fail together share it.
    reopening: tokio::sync::Mutex<()>,
}

impl ReconnectingDriver {
    pub fn new(first: Arc<dyn SqlDriver>, connector: Connector) -> Self {
        Self {
            dialect: first.dialect(),
            current: Mutex::new(first),
            connector,
            focus: Mutex::new(None),
            reconnects: AtomicU64::new(0),
            reopening: tokio::sync::Mutex::new(()),
        }
    }

    /// How many times the session was replaced since it opened.
    pub fn reconnects(&self) -> u64 {
        self.reconnects.load(Ordering::SeqCst)
    }

    /// Replaces the session with a fresh one now, whatever the state of the
    /// old one. This is the manual Reconnect.
    pub async fn reconnect(&self) -> Result<()> {
        let old = self.current();
        self.reopen(&old, true).await.map(drop)
    }

    fn current(&self) -> Arc<dyn SqlDriver> {
        self.current
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Replaces `old` when it is still the session in use and, unless
    /// `force`, does not answer a ping. Returns whether a different session
    /// is now in place.
    async fn reopen(&self, old: &Arc<dyn SqlDriver>, force: bool) -> Result<bool> {
        let _one_at_a_time = self.reopening.lock().await;
        if !same(&self.current(), old) {
            // Another call replaced it while this one waited.
            return Ok(true);
        }
        if !force && old.ping().await.is_ok() {
            return Ok(false);
        }
        let fresh = (self.connector)().await?;
        let focus = self
            .focus
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(schema) = focus {
            fresh.use_schema(&schema).await?;
        }
        *self.current.lock().unwrap_or_else(PoisonError::into_inner) = fresh;
        self.reconnects.fetch_add(1, Ordering::SeqCst);
        Ok(true)
    }

    /// The session for a call that may write: pinged first, and replaced
    /// when it does not answer.
    async fn live(&self) -> Result<Arc<dyn SqlDriver>> {
        let session = self.current();
        if let Err(lost) = session.ping().await {
            self.reopen(&session, true)
                .await
                .map_err(|error| reconnect_failed(&lost, error))?;
            return Ok(self.current());
        }
        Ok(session)
    }

    /// After `session` failed with a connection error on a call that may
    /// have written: replaces a dead session and explains what that means
    /// for the call. Runs the call again with `retry` only when it is safe.
    async fn after_lost_write<T>(
        &self,
        session: &Arc<dyn SqlDriver>,
        lost: String,
        unsure: &str,
        retry: Option<BoxFuture<'_, Result<T>>>,
    ) -> Result<T> {
        match self.reopen(session, false).await {
            Ok(true) => match retry {
                Some(call) => call.await,
                None => Err(SqlError::Connection(format!(
                    "{lost}. krust reconnected, but {unsure}"
                ))),
            },
            Ok(false) => Err(SqlError::Connection(lost)),
            Err(error) => Err(reconnect_failed(&SqlError::Connection(lost), error)),
        }
    }
}

fn same(a: &Arc<dyn SqlDriver>, b: &Arc<dyn SqlDriver>) -> bool {
    std::ptr::addr_eq(Arc::as_ptr(a), Arc::as_ptr(b))
}

fn reconnect_failed(lost: &SqlError, error: SqlError) -> SqlError {
    SqlError::Connection(format!(
        "{lost}. Reconnecting failed: {error}. Use Reconnect to try again"
    ))
}

/// Runs a read on the current session, and once more on a fresh session
/// when the connection turns out to be gone.
macro_rules! read_with_retry {
    ($self:ident, |$session:ident| $call:expr) => {{
        let $session = $self.current();
        match $call.await {
            Err(SqlError::Connection(lost)) => match $self.reopen(&$session, false).await {
                Ok(true) => {
                    let $session = $self.current();
                    $call.await
                }
                Ok(false) => Err(SqlError::Connection(lost)),
                Err(error) => Err(reconnect_failed(&SqlError::Connection(lost), error)),
            },
            other => other,
        }
    }};
}

#[async_trait]
impl SqlDriver for ReconnectingDriver {
    fn dialect(&self) -> Dialect {
        self.dialect
    }

    async fn schemas(&self) -> Result<Vec<String>> {
        read_with_retry!(self, |session| session.schemas())
    }

    async fn tables(&self, schema: &str) -> Result<Vec<TableInfo>> {
        read_with_retry!(self, |session| session.tables(schema))
    }

    async fn describe(&self, table: &TableRef) -> Result<TableDetails> {
        read_with_retry!(self, |session| session.describe(table))
    }

    async fn referenced_by(&self, table: &TableRef) -> Result<Vec<ReferencingKey>> {
        read_with_retry!(self, |session| session.referenced_by(table))
    }

    async fn execute(&self, sql: &str) -> Result<Vec<Outcome>> {
        let session = self.live().await?;
        match session.execute(sql).await {
            Err(SqlError::Connection(lost)) => {
                let retry = is_read_only(sql, self.dialect).then(|| {
                    Box::pin(async move { self.current().execute(sql).await }) as BoxFuture<'_, _>
                });
                self.after_lost_write(
                    &session,
                    lost,
                    "the statement may not have run: check, then run it again",
                    retry,
                )
                .await
            }
            other => other,
        }
    }

    async fn browse(&self, browse: &Browse) -> Result<ResultSet> {
        read_with_retry!(self, |session| session.browse(browse))
    }

    async fn count(&self, table: &TableRef, filter: Option<&Filter>) -> Result<u64> {
        read_with_retry!(self, |session| session.count(table, filter))
    }

    async fn estimate(&self, table: &TableRef, filter: Option<&Filter>) -> Result<u64> {
        read_with_retry!(self, |session| session.estimate(table, filter))
    }

    async fn apply(&self, statements: &[Statement]) -> Result<Vec<u64>> {
        let session = self.live().await?;
        match session.apply(statements).await {
            Err(SqlError::Connection(lost)) => {
                self.after_lost_write(
                    &session,
                    lost,
                    "the changes may not have been saved: refresh to check",
                    None,
                )
                .await
            }
            other => other,
        }
    }

    async fn apply_ddl(&self, statements: &[String]) -> Result<()> {
        let session = self.live().await?;
        match session.apply_ddl(statements).await {
            Err(SqlError::Connection(lost)) => {
                self.after_lost_write(
                    &session,
                    lost,
                    "the structure changes may not have been applied: refresh to check",
                    None,
                )
                .await
            }
            other => other,
        }
    }

    async fn type_cast(&self, from: &str, to: &str) -> Result<Option<String>> {
        read_with_retry!(self, |session| session.type_cast(from, to))
    }

    async fn databases(&self) -> Result<Vec<String>> {
        read_with_retry!(self, |session| session.databases())
    }

    async fn current_database(&self) -> Result<Option<String>> {
        read_with_retry!(self, |session| session.current_database())
    }

    async fn use_schema(&self, schema: &str) -> Result<()> {
        read_with_retry!(self, |session| session.use_schema(schema))?;
        *self.focus.lock().unwrap_or_else(PoisonError::into_inner) = Some(schema.to_owned());
        Ok(())
    }

    async fn named_types(&self) -> Result<Vec<NamedType>> {
        read_with_retry!(self, |session| session.named_types())
    }

    async fn catalog_tables(&self, schemas: &[String]) -> Result<Vec<CatalogTable>> {
        read_with_retry!(self, |session| session.catalog_tables(schemas))
    }

    async fn cancel(&self) -> Result<()> {
        self.current().cancel().await
    }

    async fn ping(&self) -> Result<()> {
        self.current().ping().await
    }
}

/// Whether `sql` is one statement that only reads, so running it again on a
/// new session cannot change data twice. When in doubt, the answer is no.
fn is_read_only(sql: &str, dialect: Dialect) -> bool {
    let statements = super::query::split_statements(sql, dialect);
    let [statement] = statements.as_slice() else {
        return false;
    };
    let words: Vec<String> = code_words(statement.sql, dialect);
    let Some(first) = words.first() else {
        return false;
    };
    let reads = match first.as_str() {
        "SELECT" | "SHOW" | "DESCRIBE" | "DESC" | "VALUES" | "TABLE" => true,
        // `EXPLAIN ANALYZE` runs the statement.
        "EXPLAIN" => !words.iter().any(|word| word == "ANALYZE"),
        _ => false,
    };
    // `SELECT … INTO` writes a table, a variable or a file; `FOR UPDATE`
    // takes locks that belonged to the lost transaction.
    reads && !words.iter().any(|word| word == "INTO" || word == "UPDATE")
}

/// The words of `sql` in upper case, outside comments, strings and quoted
/// names.
fn code_words(sql: &str, dialect: Dialect) -> Vec<String> {
    let bytes = sql.as_bytes();
    let mut words = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'-' && bytes.get(i + 1) == Some(&b'-') || dialect == Dialect::MariaDb && b == b'#'
        {
            i = sql[i..].find('\n').map_or(sql.len(), |end| i + end);
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i = sql[i + 2..]
                .find("*/")
                .map_or(sql.len(), |end| i + 2 + end + 2);
        } else if matches!(b, b'\'' | b'"' | b'`') {
            i = sql[i + 1..]
                .find(b as char)
                .map_or(sql.len(), |end| i + 1 + end + 1);
        } else if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            words.push(sql[start..i].to_ascii_uppercase());
        } else {
            i += sql[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    words
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::model::{Cell, Column, ColumnKind};

    /// A session that can be "dropped" from the outside, and records what
    /// ran on it.
    struct FakeSession {
        id: u64,
        dead: AtomicBool,
        ran: Mutex<Vec<String>>,
    }

    impl FakeSession {
        fn new(id: u64) -> Arc<Self> {
            Arc::new(Self {
                id,
                dead: AtomicBool::new(false),
                ran: Mutex::new(Vec::new()),
            })
        }

        fn check(&self, what: &str) -> Result<()> {
            if self.dead.load(Ordering::SeqCst) {
                return Err(SqlError::Connection(
                    "Connection to the server is closed.".into(),
                ));
            }
            self.ran.lock().unwrap().push(what.to_owned());
            Ok(())
        }

        fn ran(&self) -> Vec<String> {
            self.ran.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl SqlDriver for FakeSession {
        fn dialect(&self) -> Dialect {
            Dialect::Postgres
        }
        async fn schemas(&self) -> Result<Vec<String>> {
            self.check("schemas")?;
            Ok(vec![format!("session{}", self.id)])
        }
        async fn tables(&self, _: &str) -> Result<Vec<TableInfo>> {
            self.check("tables").map(|()| Vec::new())
        }
        async fn describe(&self, _: &TableRef) -> Result<TableDetails> {
            unimplemented!()
        }
        async fn referenced_by(&self, _: &TableRef) -> Result<Vec<ReferencingKey>> {
            unimplemented!()
        }
        async fn execute(&self, sql: &str) -> Result<Vec<Outcome>> {
            self.check(sql)?;
            let mut rows = ResultSet::new(vec![Column {
                name: "session".into(),
                db_type: "int".into(),
                kind: ColumnKind::Integer,
            }]);
            rows.push_row([Cell::Text(self.id.to_string())]);
            Ok(vec![Outcome::Rows(rows)])
        }
        async fn browse(&self, _: &Browse) -> Result<ResultSet> {
            unimplemented!()
        }
        async fn count(&self, _: &TableRef, _: Option<&Filter>) -> Result<u64> {
            self.check("count").map(|()| self.id)
        }
        async fn estimate(&self, _: &TableRef, _: Option<&Filter>) -> Result<u64> {
            unimplemented!()
        }
        async fn apply(&self, _: &[Statement]) -> Result<Vec<u64>> {
            self.check("apply").map(|()| vec![1])
        }
        async fn apply_ddl(&self, _: &[String]) -> Result<()> {
            unimplemented!()
        }
        async fn use_schema(&self, schema: &str) -> Result<()> {
            self.check(&format!("use {schema}"))
        }
        async fn cancel(&self) -> Result<()> {
            Ok(())
        }
        async fn ping(&self) -> Result<()> {
            if self.dead.load(Ordering::SeqCst) {
                Err(SqlError::Connection("closed".into()))
            } else {
                Ok(())
            }
        }
    }

    /// A reconnecting driver over fake sessions, and every session it opened.
    fn fixture() -> (ReconnectingDriver, Arc<Mutex<Vec<Arc<FakeSession>>>>) {
        let opened = Arc::new(Mutex::new(vec![FakeSession::new(0)]));
        let first = opened.lock().unwrap()[0].clone();
        let sessions = opened.clone();
        let connector: Connector = Box::new(move || {
            let sessions = sessions.clone();
            Box::pin(async move {
                let mut sessions = sessions.lock().unwrap();
                let fresh = FakeSession::new(sessions.len() as u64);
                sessions.push(fresh.clone());
                Ok(fresh as Arc<dyn SqlDriver>)
            })
        });
        (ReconnectingDriver::new(first, connector), opened)
    }

    fn drop_session(opened: &Mutex<Vec<Arc<FakeSession>>>, index: usize) {
        opened.lock().unwrap()[index]
            .dead
            .store(true, Ordering::SeqCst);
    }

    fn session_id(outcomes: &[Outcome]) -> String {
        let Outcome::Rows(rows) = &outcomes[0] else {
            panic!("expected rows");
        };
        match &rows.row(0)[0] {
            Cell::Text(text) => text.clone(),
            other => panic!("unexpected cell {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_read_after_a_drop_runs_again_on_a_new_session_in_the_same_schema() {
        let (driver, opened) = fixture();
        driver.use_schema("sales").await.unwrap();
        drop_session(&opened, 0);

        assert_eq!(driver.schemas().await.unwrap(), ["session1"]);
        assert_eq!(driver.reconnects(), 1);
        assert_eq!(opened.lock().unwrap()[1].ran(), ["use sales", "schemas"]);
        // Later calls stay on the new session.
        assert_eq!(
            driver.count(&TableRef::new("s", "t"), None).await.unwrap(),
            1
        );
        assert_eq!(driver.reconnects(), 1);
    }

    #[tokio::test]
    async fn user_sql_goes_to_a_live_session_after_the_old_one_dropped_while_idle() {
        let (driver, opened) = fixture();
        drop_session(&opened, 0);

        let outcomes = driver.execute("UPDATE t SET a = 1").await.unwrap();
        assert_eq!(session_id(&outcomes), "1");
        assert_eq!(driver.reconnects(), 1);
        assert!(opened.lock().unwrap()[0].ran().is_empty());

        drop_session(&opened, 1);
        assert_eq!(driver.apply(&[]).await.unwrap(), [1]);
        assert_eq!(driver.reconnects(), 2);
        assert_eq!(opened.lock().unwrap()[2].ran(), ["apply"]);
    }

    /// A session whose ping still answers but whose next call fails, as when
    /// the server drops it mid-call.
    struct DropsOnCall(Arc<FakeSession>);

    #[async_trait]
    impl SqlDriver for DropsOnCall {
        fn dialect(&self) -> Dialect {
            Dialect::Postgres
        }
        async fn schemas(&self) -> Result<Vec<String>> {
            unimplemented!()
        }
        async fn tables(&self, _: &str) -> Result<Vec<TableInfo>> {
            unimplemented!()
        }
        async fn describe(&self, _: &TableRef) -> Result<TableDetails> {
            unimplemented!()
        }
        async fn referenced_by(&self, _: &TableRef) -> Result<Vec<ReferencingKey>> {
            unimplemented!()
        }
        async fn execute(&self, sql: &str) -> Result<Vec<Outcome>> {
            self.0.ran.lock().unwrap().push(sql.to_owned());
            self.0.dead.store(true, Ordering::SeqCst);
            Err(SqlError::Connection(
                "connection reset (os error 10054)".into(),
            ))
        }
        async fn browse(&self, _: &Browse) -> Result<ResultSet> {
            unimplemented!()
        }
        async fn count(&self, _: &TableRef, _: Option<&Filter>) -> Result<u64> {
            unimplemented!()
        }
        async fn estimate(&self, _: &TableRef, _: Option<&Filter>) -> Result<u64> {
            unimplemented!()
        }
        async fn apply(&self, _: &[Statement]) -> Result<Vec<u64>> {
            self.0.dead.store(true, Ordering::SeqCst);
            Err(SqlError::Connection(
                "connection reset (os error 10054)".into(),
            ))
        }
        async fn apply_ddl(&self, _: &[String]) -> Result<()> {
            unimplemented!()
        }
        async fn cancel(&self) -> Result<()> {
            Ok(())
        }
        async fn ping(&self) -> Result<()> {
            self.0.ping().await
        }
    }

    fn mid_call_fixture() -> (ReconnectingDriver, Arc<FakeSession>, Arc<FakeSession>) {
        let first = FakeSession::new(0);
        let second = FakeSession::new(1);
        let next = second.clone();
        let connector: Connector = Box::new(move || {
            let next = next.clone();
            Box::pin(async move { Ok(next as Arc<dyn SqlDriver>) })
        });
        let driver = ReconnectingDriver::new(Arc::new(DropsOnCall(first.clone())), connector);
        (driver, first, second)
    }

    #[tokio::test]
    async fn a_write_cut_off_mid_call_is_not_run_again() {
        let (driver, first, second) = mid_call_fixture();
        let error = driver.execute("DELETE FROM t").await.unwrap_err();
        let SqlError::Connection(message) = error else {
            panic!("expected a connection error");
        };
        assert!(message.contains("os error 10054"), "{message}");
        assert!(message.contains("may not have run"), "{message}");
        assert_eq!(first.ran(), ["DELETE FROM t"]);
        assert!(second.ran().is_empty(), "the write must not run twice");
        assert_eq!(driver.reconnects(), 1);
        // The next statement runs on the new session.
        assert_eq!(session_id(&driver.execute("SELECT 1").await.unwrap()), "1");

        let (driver, _, second) = mid_call_fixture();
        let error = driver.apply(&[]).await.unwrap_err();
        assert!(
            error.to_string().contains("may not have been saved"),
            "{error}"
        );
        assert!(second.ran().is_empty());
    }

    #[tokio::test]
    async fn a_read_only_statement_cut_off_mid_call_runs_again() {
        let (driver, first, second) = mid_call_fixture();
        let outcomes = driver
            .execute("-- check\nSELECT count(*) FROM t")
            .await
            .unwrap();
        assert_eq!(session_id(&outcomes), "1");
        assert_eq!(first.ran().len(), 1);
        assert_eq!(second.ran(), ["-- check\nSELECT count(*) FROM t"]);
    }

    #[tokio::test]
    async fn a_connection_error_on_a_live_session_is_returned_as_is() {
        struct Broken;
        #[async_trait]
        impl SqlDriver for Broken {
            fn dialect(&self) -> Dialect {
                Dialect::MariaDb
            }
            async fn schemas(&self) -> Result<Vec<String>> {
                Err(SqlError::Connection("the server returned no row".into()))
            }
            async fn tables(&self, _: &str) -> Result<Vec<TableInfo>> {
                unimplemented!()
            }
            async fn describe(&self, _: &TableRef) -> Result<TableDetails> {
                unimplemented!()
            }
            async fn referenced_by(&self, _: &TableRef) -> Result<Vec<ReferencingKey>> {
                unimplemented!()
            }
            async fn execute(&self, _: &str) -> Result<Vec<Outcome>> {
                unimplemented!()
            }
            async fn browse(&self, _: &Browse) -> Result<ResultSet> {
                unimplemented!()
            }
            async fn count(&self, _: &TableRef, _: Option<&Filter>) -> Result<u64> {
                unimplemented!()
            }
            async fn estimate(&self, _: &TableRef, _: Option<&Filter>) -> Result<u64> {
                unimplemented!()
            }
            async fn apply(&self, _: &[Statement]) -> Result<Vec<u64>> {
                unimplemented!()
            }
            async fn apply_ddl(&self, _: &[String]) -> Result<()> {
                unimplemented!()
            }
            async fn cancel(&self) -> Result<()> {
                Ok(())
            }
        }
        let connector: Connector = Box::new(|| Box::pin(async { panic!("must not reconnect") }));
        let driver = ReconnectingDriver::new(Arc::new(Broken), connector);
        assert_eq!(
            driver.schemas().await,
            Err(SqlError::Connection("the server returned no row".into()))
        );
        assert_eq!(driver.reconnects(), 0);
    }

    #[tokio::test]
    async fn a_failed_reconnect_says_so_and_the_manual_reconnect_recovers() {
        let fails = Arc::new(AtomicBool::new(true));
        let first = FakeSession::new(0);
        let gate = fails.clone();
        let connector: Connector = Box::new(move || {
            let fails = gate.load(Ordering::SeqCst);
            Box::pin(async move {
                if fails {
                    Err(SqlError::Connection(
                        "Connection refused (os error 111)".into(),
                    ))
                } else {
                    Ok(FakeSession::new(9) as Arc<dyn SqlDriver>)
                }
            })
        });
        let driver = ReconnectingDriver::new(first.clone(), connector);
        first.dead.store(true, Ordering::SeqCst);

        let error = driver.execute("SELECT 1").await.unwrap_err().to_string();
        assert!(error.contains("Reconnecting failed"), "{error}");
        assert!(error.contains("os error 111"), "{error}");
        assert!(error.contains("Reconnect"), "{error}");
        assert_eq!(driver.reconnects(), 0);

        fails.store(false, Ordering::SeqCst);
        driver.reconnect().await.unwrap();
        assert_eq!(driver.reconnects(), 1);
        assert_eq!(session_id(&driver.execute("SELECT 1").await.unwrap()), "9");
    }

    #[test]
    fn only_single_reading_statements_count_as_read_only() {
        let pg = Dialect::Postgres;
        for sql in [
            "SELECT 1",
            "  -- note\n select * from t where a = 'INSERT INTO'",
            "SHOW server_version",
            "EXPLAIN SELECT 1",
            "VALUES (1)",
            "TABLE t;",
        ] {
            assert!(is_read_only(sql, pg), "{sql}");
        }
        for sql in [
            "UPDATE t SET a = 1",
            "SELECT 1; DELETE FROM t",
            "SELECT * INTO copy FROM t",
            "SELECT * FROM t FOR UPDATE",
            "EXPLAIN ANALYZE DELETE FROM t",
            "WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d",
            "BEGIN",
            "",
        ] {
            assert!(!is_read_only(sql, pg), "{sql}");
        }
        assert!(is_read_only("# c\nDESCRIBE t", Dialect::MariaDb));
    }
}
