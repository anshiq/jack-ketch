use crate::policy::Denial;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Denied(#[from] Denial),
    #[error("unknown process {0:?}")]
    UnknownProcess(String),
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Precondition(String),
    #[error(transparent)]
    Process(#[from] jk_supervisor::Error),
    #[error("confirmation_required: {0}. Ask the user to approve this request, then call again with confirmed=true.")]
    Confirm(String),
    #[error(transparent)]
    Credential(#[from] jk_credentials::CredentialError),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

pub(crate) fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}
