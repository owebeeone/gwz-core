use crate::model;

use super::generated;

impl Eq for generated::MergeRecordRequiredWave {}
impl Eq for generated::MergeRecordCompatibilityContext {}

/// Both lists have the same names: each side names its own, so a code that only one of them
/// has does not compile.
macro_rules! same_codes {
    ($($code:ident),* $(,)?) => {
        impl From<model::ErrorCode> for generated::GwzErrorCode {
            fn from(value: model::ErrorCode) -> Self {
                match value {
                    $(model::ErrorCode::$code => Self::$code,)*
                }
            }
        }

        impl From<generated::GwzErrorCode> for model::ErrorCode {
            fn from(value: generated::GwzErrorCode) -> Self {
                match value {
                    $(generated::GwzErrorCode::$code => Self::$code,)*
                }
            }
        }
    };
}

same_codes!(
    Ok,
    InvalidRequest,
    WorkspaceNotFound,
    WorkspaceAlreadyExists,
    NestedWorkspace,
    ManifestNotFound,
    ManifestInvalid,
    SchemaUnsupported,
    MemberNotFound,
    MemberInactive,
    PathEscape,
    PathCollision,
    PathReserved,
    UnsupportedSourceKind,
    UnsupportedOperation,
    DirtyMember,
    DivergedMember,
    MissingRemote,
    SnapshotNotFound,
    LockNotFound,
    TagNotFound,
    TagInvalid,
    RemoteRejected,
    GitCommandFailed,
    ExternalToolMissing,
    OperationNotFound,
    AttributionDenied,
    PermissionDenied,
    IoError,
    InternalError,
    BranchDetachedHead,
    BranchUnbornHead,
    BranchMixed,
    StashNotFound,
    StashIncomplete,
    StashConflict,
    SourceIdentityMismatch,
    DeprecatedOperation,
    MergeValidationFailed,
    MergeIdMismatch,
    MergeDrift,
    OpenOperation,
    MergeRecoveryRequired,
    MergePhaseUnsupported,
    RootMergeNotYetSupported,
    MergeRecordUnreadable,
    UnsupportedRecordVersion,
    UnsupportedLegacyMode,
    ArchivedRecordUnreadable,
    UnexpectedAcceptanceEvidence,
    AcceptanceInputDrift,
    CandidateIntegrityMismatch,
    AmbiguousEvidenceCommit,
    RecordedEvidenceDrift,
    PublicationPrefixMismatch,
    PublishedCandidateMismatch,
    PreservationEvidenceMismatch,
    RollbackEvidenceMismatch,
    UnexpectedPublicationEvidence,
    TerminalEvidenceMismatch,
    RecoveryEvidenceMismatch,
    TerminalRollbackMismatch,
    UnknownLocal,
    UnsupportedSourceLayout,
    CopyFailed,
    SourceDrift,
    DestinationIncomplete,
    PairingMismatch,
    ImportIncomplete,
    UnwaivedHazard,
    UnknownEvidence,
    DisposalIncomplete,
    UrlSchemeUnavailable,
    RemoteUnreachable,
    RemoteTimedOut,
    ConnectionLost,
    SignInRefused,
    ServerIdentityRefused,
    RemoteProtocolError,
    Cancelled,
    RemoteBusy,
);

impl From<model::SourceKind> for generated::SourceKind {
    fn from(value: model::SourceKind) -> Self {
        match value {
            model::SourceKind::Git => Self::Git,
            model::SourceKind::Archive => Self::Archive,
            model::SourceKind::Package => Self::Package,
            model::SourceKind::Local => Self::Local,
            model::SourceKind::Generated => Self::Generated,
        }
    }
}

impl From<crate::artifact::ArtifactSourceKind> for generated::SourceKind {
    fn from(value: crate::artifact::ArtifactSourceKind) -> Self {
        match value {
            crate::artifact::ArtifactSourceKind::Git => Self::Git,
            crate::artifact::ArtifactSourceKind::Archive => Self::Archive,
            crate::artifact::ArtifactSourceKind::Package => Self::Package,
            crate::artifact::ArtifactSourceKind::Local => Self::Local,
            crate::artifact::ArtifactSourceKind::Generated => Self::Generated,
        }
    }
}

impl From<model::SyncBehavior> for generated::SyncBehavior {
    fn from(value: model::SyncBehavior) -> Self {
        match value {
            model::SyncBehavior::FetchOnly => Self::FetchOnly,
            model::SyncBehavior::FfOnly => Self::FfOnly,
            model::SyncBehavior::Merge => Self::Merge,
            model::SyncBehavior::Rebase => Self::Rebase,
            model::SyncBehavior::Reset => Self::Reset,
            model::SyncBehavior::DriverSelected => Self::DriverSelected,
        }
    }
}

impl From<model::PartialBehavior> for generated::PartialBehavior {
    fn from(value: model::PartialBehavior) -> Self {
        match value {
            model::PartialBehavior::Atomic => Self::Atomic,
            model::PartialBehavior::Partial => Self::Partial,
        }
    }
}

impl From<model::DestructiveBehavior> for generated::DestructiveBehavior {
    fn from(value: model::DestructiveBehavior) -> Self {
        match value {
            model::DestructiveBehavior::Refuse => Self::Refuse,
            model::DestructiveBehavior::Allow => Self::Allow,
        }
    }
}

impl From<model::UnsupportedMemberBehavior> for generated::UnsupportedMemberBehavior {
    fn from(value: model::UnsupportedMemberBehavior) -> Self {
        match value {
            model::UnsupportedMemberBehavior::Fail => Self::Fail,
            model::UnsupportedMemberBehavior::Skip => Self::Skip,
        }
    }
}

impl From<&model::OperationActor> for generated::OperationActor {
    fn from(value: &model::OperationActor) -> Self {
        Self {
            actor_id: value.actor_id.clone(),
            display_name: value.display_name.clone(),
            email: value.email.clone(),
            authority: value.authority.clone(),
        }
    }
}

impl From<&model::GitObjectIdentity> for generated::GitObjectIdentity {
    fn from(value: &model::GitObjectIdentity) -> Self {
        Self {
            name: value.name.clone(),
            email: value.email.clone(),
            time_ms: value.time_ms.map(|time| time.0),
            timezone_offset_minutes: value.timezone_offset_minutes,
        }
    }
}

impl From<&model::OperationAttribution> for generated::OperationAttribution {
    fn from(value: &model::OperationAttribution) -> Self {
        Self {
            actor: value.actor.as_ref().map(Into::into),
            git_author: value.git_author.as_ref().map(Into::into),
            git_committer: value.git_committer.as_ref().map(Into::into),
            credential_ref: value.credential_ref.clone(),
        }
    }
}

impl From<&model::Selection> for generated::Selection {
    fn from(value: &model::Selection) -> Self {
        Self {
            all: Some(value.all),
            member_ids: value.member_ids.iter().map(ToString::to_string).collect(),
            paths: value.paths.clone(),
            targets: Vec::new(),
            exclude_targets: Vec::new(),
        }
    }
}

impl From<&model::OperationPolicy> for generated::OperationPolicy {
    fn from(value: &model::OperationPolicy) -> Self {
        Self {
            partial: Some(value.partial.into()),
            destructive: Some(value.destructive.into()),
            sync: Some(value.sync.into()),
            unsupported_member: Some(value.unsupported_member.into()),
            remote: value.remote.clone(),
            concurrency: value.concurrency.map(|value| value as i64),
            // Progress coalescing and per-host limits are read directly from the
            // wire policy by handlers; the internal model does not carry them.
            progress_min_interval_ms: None,
            max_connections_per_host: None,
        }
    }
}

impl From<&model::ModelError> for generated::GwzError {
    fn from(value: &model::ModelError) -> Self {
        let target_kind = if value.member_id.as_deref() == Some("@root")
            && value.member_path.as_deref() == Some(".")
        {
            Some(generated::TargetKind::Root)
        } else if value.member_id.is_some() || value.member_path.is_some() {
            Some(generated::TargetKind::Member)
        } else {
            None
        };
        Self {
            code: value.code.into(),
            message: value.message.clone(),
            member_id: value.member_id.clone(),
            member_path: value.member_path.clone(),
            target_kind,
            detail: None,
            record_context: value.record_context.as_deref().cloned(),
        }
    }
}

impl From<&model::RemoteSpec> for generated::RemoteSpec {
    fn from(value: &model::RemoteSpec) -> Self {
        Self {
            name: value.name.clone(),
            url: value.url.clone(),
            fetch: Some(value.fetch),
            push: Some(value.push),
        }
    }
}

impl From<&model::DesiredRef> for generated::DesiredRef {
    fn from(value: &model::DesiredRef) -> Self {
        Self {
            branch: value.branch.clone(),
            commit: value.commit.clone(),
            git_tag: value.git_tag.clone(),
            local_only: value.local_only,
        }
    }
}

impl From<&model::MemberSpec> for generated::MemberSpec {
    fn from(value: &model::MemberSpec) -> Self {
        Self {
            private: value.private.then_some(true),
            member_id: value.id.to_string(),
            path: value.path.clone(),
            source_id: value.source_id.to_string(),
            source_kind: value.source_kind.into(),
            active: value.active,
            desired: value.desired.as_ref().map(Into::into),
            remotes: value.remotes.iter().map(Into::into).collect(),
        }
    }
}

impl From<&model::ResolvedMemberState> for generated::ResolvedMemberState {
    fn from(value: &model::ResolvedMemberState) -> Self {
        Self {
            member_id: value.member_id.to_string(),
            path: value.path.clone(),
            source_id: value.source_id.to_string(),
            source_kind: value.source_kind.into(),
            commit: value.commit.clone(),
            branch: value.branch.clone(),
            detached: Some(value.detached),
            upstream: value.upstream.clone(),
            dirty: Some(value.dirty),
            materialized: value.materialized,
            remotes: value.remotes.iter().map(Into::into).collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_error_codes_convert_to_protocol_codes() {
        let code: generated::GwzErrorCode = model::ErrorCode::DivergedMember.into();
        assert_eq!(code, generated::GwzErrorCode::DivergedMember);
        assert_eq!(code.wire(), 16);
        assert_eq!(
            model::ErrorCode::from(code),
            model::ErrorCode::DivergedMember
        );
    }

    #[test]
    fn model_error_member_context_converts_to_structured_protocol_fields() {
        let model_error =
            model::ModelError::new(model::ErrorCode::GitCommandFailed, "source ref not found")
                .with_member("mem_lib", "repos/lib");

        let error = generated::GwzError::from(&model_error);

        assert_eq!(error.code, generated::GwzErrorCode::GitCommandFailed);
        assert_eq!(error.member_id.as_deref(), Some("mem_lib"));
        assert_eq!(error.member_path.as_deref(), Some("repos/lib"));
        assert_eq!(error.target_kind, Some(generated::TargetKind::Member));
    }

    #[test]
    fn model_error_root_context_converts_to_structured_root_fields() {
        let model_error =
            model::ModelError::new(model::ErrorCode::MergeDrift, "post-merge work exists")
                .with_member("@root", ".");

        let error = generated::GwzError::from(&model_error);

        assert_eq!(error.member_id.as_deref(), Some("@root"));
        assert_eq!(error.member_path.as_deref(), Some("."));
        assert_eq!(error.target_kind, Some(generated::TargetKind::Root));
    }
}
