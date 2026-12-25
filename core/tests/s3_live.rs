//! S3 against MinIO in `dev/compose.yaml`. Runs when `KRUST_LIVE=1`. Each
//! test makes a bucket of its own and removes it, also when it fails.

use std::{
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use krust_core::{
    connections::{ConnectError, Session, connect},
    model::{ConnectionConfig, S3Config, Secret, SshAuth, SshTunnel},
    s3::{S3Client, S3Error, Transfer},
    ssh::KnownHosts,
};

fn live() -> bool {
    let live = std::env::var("KRUST_LIVE").is_ok_and(|value| value == "1");
    if !live {
        eprintln!("skipped: set KRUST_LIVE=1 to run against dev/compose.yaml");
    }
    live
}

fn minio() -> S3Config {
    S3Config {
        endpoint: "http://127.0.0.1:19000".into(),
        region: "us-east-1".into(),
        access_key_id: "krust".into(),
        bucket: None,
        path_style: true,
        ssh: None,
    }
}

async fn open(config: &S3Config, secret: &str) -> Result<S3Client, S3Error> {
    S3Client::connect(config, Some(&Secret::new(secret)), None).await
}

/// Runs `test` on a new bucket, then empties and removes it.
async fn with_bucket<F>(name: &str, test: impl FnOnce(Arc<S3Client>, String) -> F)
where
    F: Future<Output = ()> + Send + 'static,
{
    let client = Arc::new(open(&minio(), "krust-dev").await.unwrap());
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let bucket = format!("krust-{name}-{unique}");
    client.create_bucket(&bucket).await.unwrap();
    let ran = tokio::spawn(test(client.clone(), bucket.clone())).await;
    let keys: Vec<String> = client
        .list_all(&bucket, "")
        .await
        .unwrap()
        .into_iter()
        .map(|object| object.key)
        .collect();
    client.delete(&bucket, &keys).await.unwrap();
    client.delete_bucket(&bucket).await.unwrap();
    ran.unwrap();
}

async fn put(client: &S3Client, bucket: &str, key: &str, bytes: &[u8]) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, bytes).unwrap();
    client
        .upload(bucket, key, &path, &Transfer::default())
        .await
        .unwrap();
}

/// Bytes that no part of the file repeats, so swapped parts show.
fn pattern(len: usize) -> Vec<u8> {
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u8
        })
        .collect()
}

#[tokio::test]
async fn wrong_keys_and_a_closed_port_fail_to_connect_in_plain_words() {
    if !live() {
        return;
    }
    let wrong = open(&minio(), "nope").await.err().unwrap();
    assert_eq!(wrong.code(), Some("SignatureDoesNotMatch"), "{wrong}");
    let closed = S3Config {
        endpoint: "http://127.0.0.1:1".into(),
        ..minio()
    };
    let error = open(&closed, "krust-dev").await.err().unwrap().to_string();
    assert!(error.starts_with("could not reach the server: "), "{error}");
    assert!(error.to_lowercase().contains("refused"), "{error}");
}

#[tokio::test]
async fn folders_list_page_by_page_and_by_prefix() {
    if !live() {
        return;
    }
    with_bucket("list", |client, bucket| async move {
        for key in [
            "docs/a.txt",
            "docs/img/x.png",
            "docs/img/y.png",
            "docs/é ü+&.txt",
            "top.txt",
        ] {
            put(&client, &bucket, key, key.as_bytes()).await;
        }
        client.create_folder(&bucket, "empty/").await.unwrap();

        let top = client.list(&bucket, "", "", None).await.unwrap();
        assert_eq!(top.folders, ["docs/", "empty/"]);
        assert_eq!(top.objects.len(), 1);
        assert_eq!(top.objects[0].key, "top.txt");
        assert_eq!(top.objects[0].size, 7);
        assert!(top.objects[0].modified.is_some());
        assert_eq!(top.next, None);

        let docs = client.list(&bucket, "docs/", "", None).await.unwrap();
        assert_eq!(docs.folders, ["docs/img/"]);
        let keys: Vec<_> = docs.objects.iter().map(|o| o.key.as_str()).collect();
        assert_eq!(keys, ["docs/a.txt", "docs/é ü+&.txt"]);
        assert_eq!(
            client.read_start(&bucket, keys[1], 100).await.unwrap(),
            keys[1].as_bytes()
        );

        let found = client.list(&bucket, "docs/", "i", None).await.unwrap();
        assert_eq!(found.folders, ["docs/img/"]);
        assert!(found.objects.is_empty());

        // The marker of an empty folder is not listed inside it.
        let empty = client.list(&bucket, "empty/", "", None).await.unwrap();
        assert!(empty.folders.is_empty() && empty.objects.is_empty());
    })
    .await;
}

#[tokio::test]
async fn a_long_folder_pages_without_gaps_and_deletes_in_batches() {
    if !live() {
        return;
    }
    with_bucket("pages", |client, bucket| async move {
        let mut puts = tokio::task::JoinSet::new();
        for worker in 0..20 {
            let (client, bucket) = (client.clone(), bucket.clone());
            puts.spawn(async move {
                for n in (worker..1100).step_by(20) {
                    client
                        .create_folder(&bucket, &format!("many/{n:04}"))
                        .await
                        .unwrap();
                }
            });
        }
        while let Some(done) = puts.join_next().await {
            done.unwrap();
        }
        let first = client.list(&bucket, "many/", "", None).await.unwrap();
        assert_eq!(first.objects.len(), 1000);
        let second = client
            .list(&bucket, "many/", "", first.next.as_deref())
            .await
            .unwrap();
        assert_eq!(second.next, None);
        let keys: Vec<String> = first
            .objects
            .into_iter()
            .chain(second.objects)
            .map(|object| object.key)
            .collect();
        let expected: Vec<String> = (0..1100).map(|n| format!("many/{n:04}")).collect();
        assert_eq!(keys, expected);
        client.delete(&bucket, &keys).await.unwrap();
        assert!(client.list_all(&bucket, "").await.unwrap().is_empty());
    })
    .await;
}

/// Definition of done, step 7: a file in parts comes back byte for byte.
#[tokio::test]
async fn a_large_file_goes_up_in_parts_and_comes_back_the_same() {
    if !live() {
        return;
    }
    with_bucket("large", |client, bucket| async move {
        let dir = tempfile::tempdir().unwrap();
        let bytes = pattern(41 * 1024 * 1024 + 3);
        let from = dir.path().join("video.mp4");
        std::fs::write(&from, &bytes).unwrap();
        let up = Transfer::default();
        client
            .upload(&bucket, "in/video.mp4", &from, &up)
            .await
            .unwrap();
        assert_eq!(up.done(), bytes.len() as u64);

        let details = client.details(&bucket, "in/video.mp4").await.unwrap();
        assert_eq!(details.size, bytes.len() as u64);
        assert_eq!(details.content_type.as_deref(), Some("video/mp4"));
        // Six parts: the ETag of a multipart upload says so.
        assert!(details.etag.unwrap().ends_with("-6"));

        // The target folder is made, and a file there is replaced.
        let to = dir.path().join("out/video.mp4");
        std::fs::create_dir(dir.path().join("out")).unwrap();
        std::fs::write(&to, "old").unwrap();
        let down = Transfer::default();
        client
            .download(&bucket, "in/video.mp4", &to, &down)
            .await
            .unwrap();
        assert_eq!(down.done(), bytes.len() as u64);
        assert!(std::fs::read(&to).unwrap() == bytes, "the bytes differ");
        assert_eq!(std::fs::read_dir(to.parent().unwrap()).unwrap().count(), 1);
    })
    .await;
}

#[tokio::test]
async fn a_cancelled_transfer_leaves_nothing_behind() {
    if !live() {
        return;
    }
    with_bucket("cancel", |client, bucket| async move {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("big.bin");
        std::fs::write(&from, pattern(200 * 1024 * 1024)).unwrap();
        let transfer = Arc::new(Transfer::default());
        let running = {
            let (client, bucket, transfer) = (client.clone(), bucket.clone(), transfer.clone());
            let from = from.clone();
            tokio::spawn(async move { client.upload(&bucket, "big.bin", &from, &transfer).await })
        };
        // Cancel once the first part is up.
        let started = Instant::now();
        while transfer.done() == 0 {
            assert!(started.elapsed() < Duration::from_secs(20));
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        transfer.cancel();
        assert_eq!(running.await.unwrap(), Err(S3Error::Cancelled));
        assert!(!client.exists(&bucket, "big.bin").await.unwrap());
        assert_eq!(
            client.unfinished_uploads(&bucket, "big.bin").await.unwrap(),
            0
        );

        // A failed download keeps the file that was there.
        let to = dir.path().join("kept.txt");
        std::fs::write(&to, "mine").unwrap();
        let error = client
            .download(&bucket, "missing", &to, &Transfer::default())
            .await
            .unwrap_err();
        assert_eq!(error.code(), Some("NoSuchKey"));
        let stopped = Transfer::default();
        stopped.cancel();
        assert_eq!(
            client.download(&bucket, "missing", &to, &stopped).await,
            Err(S3Error::Cancelled)
        );
        assert_eq!(std::fs::read_to_string(&to).unwrap(), "mine");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    })
    .await;
}

#[tokio::test]
async fn an_empty_object_previews_and_a_link_downloads_without_keys() {
    if !live() {
        return;
    }
    with_bucket("link", |client, bucket| async move {
        put(&client, &bucket, "empty.txt", b"").await;
        assert!(
            client
                .read_start(&bucket, "empty.txt", 10)
                .await
                .unwrap()
                .is_empty()
        );
        put(&client, &bucket, "a b/ü.txt", b"hello link").await;
        assert_eq!(
            client.read_start(&bucket, "a b/ü.txt", 5).await.unwrap(),
            b"hello"
        );
        let link = client
            .presigned_url(&bucket, "a b/ü.txt", Duration::from_secs(60))
            .await
            .unwrap();
        assert!(link.contains("X-Amz-Expires=60"), "{link}");
        let read = |link: String| {
            tokio::task::spawn_blocking(move || {
                ureq::get(&link)
                    .call()
                    .map(|mut answer| answer.body_mut().read_to_string().unwrap())
            })
        };
        assert_eq!(read(link.clone()).await.unwrap().unwrap(), "hello link");
        // The signature covers the key.
        let other = link.replace(".txt", ".png");
        assert!(read(other).await.unwrap().is_err());
    })
    .await;
}

/// The bastion reaches MinIO by its name on the compose network, which this
/// machine cannot resolve.
#[tokio::test]
async fn s3_goes_through_the_ssh_tunnel() {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let known_hosts = KnownHosts::new(dir.path().join("known_hosts"));
    let config = ConnectionConfig::S3(S3Config {
        endpoint: "http://minio:9000".into(),
        ssh: Some(SshTunnel {
            host: "127.0.0.1".into(),
            port: 12222,
            user: "krust".into(),
            auth: SshAuth::Password,
        }),
        ..minio()
    });
    let password = Secret::new("krust-dev");
    let opened = loop {
        match connect(
            &config,
            Some(&password),
            Some(&password),
            Some(&known_hosts),
        )
        .await
        {
            Err(ConnectError::Ssh(krust_core::ssh::SshError::UnknownHostKey(key))) => {
                known_hosts.trust(&key).unwrap();
            }
            opened => break opened.map_err(|error| error.to_string()).unwrap(),
        }
    };
    let Session::S3(client) = &opened.session else {
        panic!("an S3 session");
    };
    client.buckets().await.unwrap();
    // A link is for people outside the tunnel.
    let link = client
        .presigned_url("b", "k", Duration::from_secs(60))
        .await
        .unwrap();
    assert!(link.starts_with("http://minio:9000/b/k?"), "{link}");
}

#[tokio::test]
async fn plans_find_taken_names_and_never_write_over_a_local_file() {
    if !live() {
        return;
    }
    with_bucket("plan", |client, bucket| async move {
        for key in ["in/a.txt", "in/a (1).txt", "in/site/index.html", "in/A.txt"] {
            put(&client, &bucket, key, key.as_bytes()).await;
        }
        client.create_folder(&bucket, "in/site/").await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let site = dir.path().join("site");
        std::fs::create_dir(&site).unwrap();
        std::fs::write(site.join("index.html"), "new").unwrap();
        std::fs::write(site.join("new.css"), "new").unwrap();
        std::fs::write(dir.path().join("a.txt"), "new").unwrap();

        let (uploads, taken) = client
            .plan_upload(&bucket, "in/", vec![dir.path().join("a.txt"), site.clone()])
            .await
            .unwrap();
        let keys: Vec<_> = uploads.iter().map(|upload| upload.key.as_str()).collect();
        assert_eq!(keys, ["in/a.txt", "in/site/index.html", "in/site/new.css"]);
        assert_eq!(
            taken.iter().collect::<Vec<_>>(),
            ["in/a.txt", "in/site/index.html"]
        );
        assert_eq!(
            client.free_key(&bucket, "in/a.txt", &taken).await.unwrap(),
            "in/a (2).txt"
        );

        // `a.txt` and `site` are on disk, and `A.txt` differs only by case.
        let picks = ["in/a.txt", "in/A.txt", "in/site/"].map(str::to_owned);
        let plan = client
            .plan_download(&bucket, &picks, dir.path())
            .await
            .unwrap();
        let paths: Vec<_> = plan
            .iter()
            .map(|download| {
                let below = download.path.strip_prefix(dir.path()).unwrap();
                below.to_str().unwrap().replace('\\', "/")
            })
            .collect();
        assert!(
            paths.contains(&"site (1)/index.html".to_owned()),
            "{paths:?}"
        );
        assert_eq!(paths.len(), 3);
        let lower: std::collections::HashSet<_> =
            paths.iter().map(|path| path.to_lowercase()).collect();
        assert_eq!(lower.len(), 3, "{paths:?}");
        assert!(plan.iter().all(|download| !download.path.exists()));
    })
    .await;
}
