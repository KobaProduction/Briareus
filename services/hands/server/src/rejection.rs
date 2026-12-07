//! A caller precondition, not an infrastructure failure.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct RequestRejected(pub(crate) String);

macro_rules! require_request {
    ($condition:expr, $($arg:tt)+) => {
        if !$condition {
            return Err($crate::rejection::RequestRejected(format!($($arg)+)).into());
        }
    };
}
pub(crate) use require_request;
