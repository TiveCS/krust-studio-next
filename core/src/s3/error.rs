use std::fmt;

use aws_sdk_s3::error::{DisplayErrorContext, ProvideErrorMetadata, SdkError};

pub type Result<T> = std::result::Result<T, S3Error>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum S3Error {
    /// The store answered with an S3 error code.
    Service { code: String, message: String },
    /// The store could not be reached.
    Connection(String),
    /// Reading or writing a local file failed.
    File(String),
    /// The user stopped the transfer.
    Cancelled,
}

impl S3Error {
    /// The S3 error code, such as `AccessDenied`.
    pub fn code(&self) -> Option<&str> {
        match self {
            Self::Service { code, .. } => Some(code),
            _ => None,
        }
    }
}

impl fmt::Display for S3Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Service { code, message } if message.is_empty() => f.write_str(code),
            Self::Service { code, message } => {
                write!(f, "{} ({code})", message.trim_end_matches('.'))
            }
            Self::Connection(message) | Self::File(message) => f.write_str(message),
            Self::Cancelled => f.write_str("Cancelled"),
        }
    }
}

impl std::error::Error for S3Error {}

impl<E> From<SdkError<E>> for S3Error
where
    E: ProvideErrorMetadata + std::error::Error + Send + Sync + 'static,
{
    fn from(error: SdkError<E>) -> Self {
        match &error {
            SdkError::ServiceError(service) => {
                let status = service.raw().status().as_u16();
                // A HEAD answer has no body, so it carries only the status.
                let code = error.code().map_or_else(
                    || match status {
                        403 => "AccessDenied".to_owned(),
                        404 => "NotFound".to_owned(),
                        status => format!("HTTP {status}"),
                    },
                    str::to_owned,
                );
                Self::Service {
                    code,
                    message: error.message().unwrap_or_default().to_owned(),
                }
            }
            SdkError::TimeoutError(_) => {
                Self::Connection("the server did not answer in time".into())
            }
            SdkError::DispatchFailure(_) => {
                // The innermost cause says what happened, such as
                // "Connection refused (os error 111)".
                let mut cause: &dyn std::error::Error = &error;
                while let Some(source) = cause.source() {
                    cause = source;
                }
                Self::Connection(format!("could not reach the server: {cause}"))
            }
            _ => Self::Connection(DisplayErrorContext(&error).to_string()),
        }
    }
}
