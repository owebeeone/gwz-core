use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gwz_connect::{Failure, FailureKind, IdentityKind, Report};
use gwz_git_url::Address;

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
    failure: Arc<Mutex<Option<Broken>>>,
}

/// Why the connector that carried the call failed, and what it was to open if it could not.
type Broken = (Failure, Option<Address>);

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
            connection: None,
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
    /// The name of the remote that the call is made for.
    pub(crate) fn remote(&self) -> String {
        let row = self.row.lock().unwrap_or_else(|error| error.into_inner());
        row.remote.clone()
    }
    pub(crate) fn offered(&self, method: crate::TransportCredentialMethod) {
        let mut row = self.row.lock().unwrap_or_else(|error| error.into_inner());
        row.credential_method = method;
        row.credential_offered = true;
    }
    /// Nothing is known if there was no credential to refuse.
    pub(crate) fn rejected(&self) {
        let mut row = self.row.lock().unwrap_or_else(|error| error.into_inner());
        if row.credential_offered {
            row.authenticated = Some(false);
        }
    }
    /// The connector has a connection, or has given up.
    pub(crate) fn reached(&self, report: &Report) {
        {
            let mut row = self.row.lock().unwrap_or_else(|error| error.into_inner());
            let reused = row.connection.as_ref().is_none_or(|before| before.reused);
            let connection = row.connection.get_or_insert_default();
            connection.reused = reused && report.reused;
            connection.attempts += i64::from(report.attempts);
            connection.waiting_ms += milliseconds(report.waiting);
            connection.connecting_ms += milliseconds(report.connecting);
            connection.signing_in_ms += milliseconds(report.signing_in);
        }
        self.transferred(report.transferring);
        match report.identity {
            Some(IdentityKind::Agent) => self.offered(crate::TransportCredentialMethod::Agent),
            Some(IdentityKind::KeyFile) => self.offered(crate::TransportCredentialMethod::File),
            Some(IdentityKind::Helper) => self.offered(crate::TransportCredentialMethod::Helper),
            Some(IdentityKind::Password | IdentityKind::Session) => {
                self.offered(crate::TransportCredentialMethod::Unknown);
            }
            None => {}
        }
    }
    pub(crate) fn transferred(&self, time: Duration) {
        let mut row = self.row.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(connection) = &mut row.connection {
            connection.transferring_ms += milliseconds(time);
        }
    }
    /// The connector failed, and libgit2 will give up the call. `address` is what could
    /// not be opened.
    pub(crate) fn broken(&self, failure: Failure, address: Option<Address>) {
        if let Some(report) = failure.report() {
            self.reached(report);
        }
        if failure.kind() == FailureKind::SignInRefused {
            self.rejected();
        }
        *self
            .failure
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some((failure, address));
    }
    /// The error for the libgit2 call this attempt made.
    pub(crate) fn failed(&self, error: git2::Error) -> ModelError {
        let failure = self
            .failure
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match &*failure {
            Some((failure, address)) => remote_failure::carried_error(failure, address.as_ref()),
            None => remote_failure::remote_error(error),
        }
    }
    pub(crate) fn succeeded(&self) {
        let mut row = self.row.lock().unwrap_or_else(|error| error.into_inner());
        if row.credential_offered {
            row.authenticated = Some(true);
        }
    }
}

fn milliseconds(time: Duration) -> i64 {
    i64::try_from(time.as_millis()).unwrap_or(i64::MAX)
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
        refused.rejected();
        assert_eq!(observations.snapshot()[1].authenticated, None);
        refused.offered(crate::TransportCredentialMethod::File);
        refused.rejected();
        assert_eq!(observations.snapshot()[1].authenticated, Some(false));
        assert!(
            !format!("{:?}", observations.snapshot()).contains("private-key-must-not-be-reported")
        );
        assert!(TransportObservations::default().snapshot().is_empty());
    }
}
