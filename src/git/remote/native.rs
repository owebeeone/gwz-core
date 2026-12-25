//! The remote calls of the libgit2 backend.

use std::path::Path;

use gwz_connect::CallContext;

use super::RemoteGit;
use super::stop::run;
use crate::git::gitbackend::{push_plan, transport};
use crate::git::*;
use crate::model::ModelResult;

macro_rules! contact {
    ($name:ident($($arg:ident: $arg_type:ty),*) -> $result:ty => $module:ident::$function:ident) => {
        fn $name(&self, call: &CallContext $(, $arg: $arg_type)*) -> ModelResult<$result> {
            run(call, || {
                $module::$function(self, call $(, $arg)*)
                    .inspect_err(|_| self.end_if_interrupted(call))
            })
        }
    };
}

impl RemoteGit for Git2Backend {
    contact!(read_remote_file(url: &str, remote: &str, relative_path: &str) -> Option<Vec<u8>> => transport::read_remote_file);
    contact!(clone_repo_named(url: &str, path: &Path, remote: &str, progress: &dyn Fn(crate::GitTransferProgress)) -> GitCloneResult => transport::clone_repo_named);
    contact!(fetch(path: &Path, remote: &str) -> GitFetchResult => transport::fetch);
    contact!(tag_fetch(path: &Path, remote: &str) -> GitFetchResult => transport::tag_fetch);
    contact!(ls_remote(path: &Path, remote: &str) -> Vec<GitRemoteRef> => transport::ls_remote);
    contact!(ls_remote_url(path: &Path, url: &str, remote_name: &str, identity_repo: Option<&Path>) -> Vec<GitRemoteRef> => transport::ls_remote_url);
    contact!(push(path: &Path, remote: &str, refspec: &str) -> GitPushResult => transport::push);
    contact!(prepare_push(path: &Path, remote: &str, refspec: &str) -> GitPreparedPush => push_plan::prepare);
    contact!(push_prepared(path: &Path, plan: &GitPreparedPush) -> GitPushResult => transport::push_prepared);
}
