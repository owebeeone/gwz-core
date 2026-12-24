//! libssh2 on Windows opens whatever `SSH_AUTH_SOCK` names. A Git Bash (MSYS)
//! socket path is an ordinary file there, and the exchange with it never ends.

use std::ffi::OsStr;

/// Why `value` cannot be used as the SSH agent on Windows, or `None` when it
/// can: it is unset or empty, it is a local pipe `\\.\pipe\<name>`, or a
/// running Pageant is used instead and the value is not read.
pub(crate) fn refusal(value: Option<&OsStr>, pageant_running: bool) -> Option<String> {
    const PIPE: &str = r"\\.\pipe\";
    let value = value?;
    let text = value.to_string_lossy();
    let is_pipe = text
        .get(..PIPE.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(PIPE))
        && text.len() > PIPE.len()
        && !text[PIPE.len()..].contains(['\\', '/']);
    if pageant_running || text.is_empty() || is_pipe {
        return None;
    }
    let shown: String = text.chars().take(100).collect();
    Some(format!(
        "SSH_AUTH_SOCK is set to {shown:?}, a file or Git Bash (MSYS) socket path, which gwz \
         cannot use as an SSH agent on Windows. It needs a local pipe, {PIPE}<name>. Unset \
         SSH_AUTH_SOCK to use the Windows OpenSSH agent (add your key with its ssh-add), or set \
         it to the pipe your agent serves."
    ))
}

cfg_if::cfg_if! {
    if #[cfg(windows)] {
        /// [`refusal`] for this process.
        pub(crate) fn current_refusal() -> Option<String> {
            #[link(name = "user32")]
            unsafe extern "system" {
                fn FindWindowA(class: *const u8, title: *const u8) -> *mut std::ffi::c_void;
            }
            // SAFETY: both arguments are NUL-terminated strings; the window
            // handle is only compared with null. libssh2 finds Pageant so.
            let pageant = unsafe { !FindWindowA(c"Pageant".as_ptr().cast(), c"Pageant".as_ptr().cast()).is_null() };
            refusal(std::env::var_os("SSH_AUTH_SOCK").as_deref(), pageant)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_local_pipe_is_admitted() {
        let refused = |value: &str| refusal(Some(OsStr::new(value)), false);
        for pipe in [r"\\.\pipe\openssh-ssh-agent", r"\\.\PIPE\my agent"] {
            assert_eq!(refused(pipe), None, "{pipe}");
        }
        for other in [
            "/tmp/ssh-AbCd/agent.123",
            r"C:\Users\u\AppData\Local\Temp\agent.1",
            r"\\server\pipe\agent",
            r"\\.\pipe\",
            r"\\.\pipe\a\b",
        ] {
            let message = refused(other).expect(other);
            assert!(message.contains("SSH_AUTH_SOCK"), "{message}");
            assert!(message.contains(r"\\.\pipe\<name>"), "{message}");
            assert!(message.contains("Unset SSH_AUTH_SOCK"), "{message}");
        }
        assert_eq!(refusal(None, false), None);
        assert_eq!(refused(""), None);
        assert_eq!(refusal(Some(OsStr::new("/tmp/agent")), true), None);
    }
}
