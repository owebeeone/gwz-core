use std::path::Path;
use std::sync::{Arc, Mutex};

use gwz_connect::{Failure, FailureKind, IdentityKind, Report};

use super::transport_support::identity::{SelectedIdentity, Source};
use crate::git::remote_failure;
use crate::model::ModelError;

/// Observations belong to one operation; snapshots contain public metadata only.
#[derive(Clone, Debug, Default)]
pub struct TransportObservations {
    rows: Arc<Mutex<Vec<TransportAttempt>>>,
}

impl PartialEq for TransportObservations {
    fn eq(&self, other: &Self) -> bool {
        self.snapshot() == other.snapshot()
    }
}
impl Eq for TransportObservations {}

#[derive(Clone, Debug)]
pub(crate) struct TransportAttempt {
    row: Arc<Mutex<crate::TransportObservation>>,
    /// Why the connector that carried the call failed.
    failure: Arc<Mutex<Option<Failure>>>,
}

impl TransportObservations {
    pub fn snapshot(&self) -> Vec<crate::TransportObservation> {
        self.rows
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .map(|attempt| {
                attempt
                    .row
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .clone()
            })
            .collect()
    }

    /// An explicitly private member's refused fresh clone is intentionally quiet.
    pub(crate) fn forget_private_clone(&self, path: &Path) {
        let path = path.to_string_lossy();
        self.rows
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .retain(|attempt| {
                let row = attempt
                    .row
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                row.operation != crate::TransportOperation::Clone || row.repository_path != path
            });
    }

    pub(crate) fn begin(
        &self,
        path: &Path,
        remote: &str,
        operation: crate::TransportOperation,
        identity: Option<&SelectedIdentity>,
    ) -> TransportAttempt {
        let selection_source = match identity.map(|identity| identity.source) {
            Some(Source::InvocationRemote) => crate::TransportSelectionSource::InvocationRemote,
            Some(Source::InvocationDefault) => crate::TransportSelectionSource::InvocationDefault,
            Some(Source::LocalConfiguration) => crate::TransportSelectionSource::LocalConfiguration,
            None => crate::TransportSelectionSource::Ambient,
        };
        let row = crate::TransportObservation {
            repository_path: path.to_string_lossy().into_owned(),
            remote: remote.into(),
            operation,
            credential_method: if identity.is_some() {
                crate::TransportCredentialMethod::File
            } else {
                crate::TransportCredentialMethod::Unknown
            },
            selection_source,
            credential_offered: false,
            authenticated: None,
            public_key_fingerprint: None,
        };
        let attempt = TransportAttempt {
            row: Arc::new(Mutex::new(row)),
            failure: Default::default(),
        };
        self.rows
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(attempt.clone());
        attempt
    }
}

impl TransportAttempt {
    pub(crate) fn offered(&self, method: crate::TransportCredentialMethod) {
        let mut row = self.row.lock().unwrap_or_else(|error| error.into_inner());
        row.credential_method = method;
        row.credential_offered = true;
    }
    pub(crate) fn rejected(&self) {
        self.row
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .authenticated = Some(false);
    }
    /// The connector signed in, or needed not to.
    pub(crate) fn reached(&self, report: &Report) {
        match report.identity {
            Some(IdentityKind::Agent) => self.offered(crate::TransportCredentialMethod::Agent),
            Some(IdentityKind::KeyFile) => self.offered(crate::TransportCredentialMethod::File),
            Some(IdentityKind::Password) => self.offered(crate::TransportCredentialMethod::Unknown),
            None => {}
        }
    }
    /// The connector failed, and libgit2 will give up the call.
    pub(crate) fn broken(&self, failure: Failure) {
        if failure.kind() == FailureKind::SignInRefused {
            self.rejected();
        }
        *self
            .failure
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(failure);
    }
    /// The error for the libgit2 call this attempt made.
    pub(crate) fn failed(&self, error: git2::Error) -> ModelError {
        let failure = self
            .failure
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(failure) = &*failure {
            return remote_failure::carried_error(failure);
        }
        let row = self.row.lock().unwrap_or_else(|error| error.into_inner());
        remote_failure::remote_error(error, row.credential_offered)
    }
    pub(crate) fn succeeded(&self) {
        let mut row = self.row.lock().unwrap_or_else(|error| error.into_inner());
        if row.credential_offered {
            row.authenticated = Some(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selecting_or_offering_a_key_is_not_authentication_proof() {
        let observations = TransportObservations::default();
        let identity = SelectedIdentity {
            path: "private-key-must-not-be-reported".into(),
            source: Source::InvocationDefault,
        };
        let attempt = observations.begin(
            Path::new("repo"),
            "origin",
            crate::TransportOperation::Push,
            Some(&identity),
        );
        assert_eq!(observations.snapshot()[0].authenticated, None);
        attempt.offered(crate::TransportCredentialMethod::File);
        assert_eq!(observations.snapshot()[0].authenticated, None);
        attempt.succeeded();
        assert_eq!(observations.snapshot()[0].authenticated, Some(true));
        let refused = observations.begin(
            Path::new("repo"),
            "other",
            crate::TransportOperation::Fetch,
            Some(&identity),
        );
        refused.offered(crate::TransportCredentialMethod::File);
        refused.rejected();
        assert_eq!(observations.snapshot()[1].authenticated, Some(false));
        assert!(
            !format!("{:?}", observations.snapshot()).contains("private-key-must-not-be-reported")
        );
        assert!(TransportObservations::default().snapshot().is_empty());
    }
}
