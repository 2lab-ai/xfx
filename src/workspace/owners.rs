//! Whose words count in the folders above a workspace.
//!
//! The person chose the workspace, and with it what is inside. The folders
//! above it they did not choose: for a workspace under `/tmp`, anybody on the
//! machine can put an `AGENTS.md` or a `skills` folder there, and the model
//! would do what it says. fx reads them whoever owns them.
//!
//! This is about files in a folder many can write in. Who owns one of the
//! folders above can put another workspace in the place of this one, and no
//! look at a file's owner helps against that.

use std::fs::Metadata;
use std::path::Path;

/// The users whose files above a workspace are read: root, this user, and the
/// owner of the workspace, whose files inside it are read anyway -- a container
/// runs as root in a folder that is somebody's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Owners {
    #[cfg(unix)]
    me: u32,
    #[cfg(unix)]
    workspace: Option<u32>,
}

impl Owners {
    pub(crate) fn of(workspace: &Path) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Self {
                me: rustix::process::geteuid().as_raw(),
                workspace: std::fs::metadata(workspace).ok().map(|meta| meta.uid()),
            }
        }
        #[cfg(not(unix))]
        {
            let _ = workspace;
            Self::default()
        }
    }

    /// Whether what `meta` is about belongs to one of them.
    pub(crate) fn hold(&self, meta: &Metadata) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            self.are(meta.uid())
        }
        #[cfg(not(unix))]
        {
            let _ = meta;
            true
        }
    }

    #[cfg(unix)]
    fn are(&self, owner: u32) -> bool {
        owner == 0 || owner == self.me || Some(owner) == self.workspace
    }

    /// The owners as they are for somebody else in somebody else's workspace,
    /// for a test, which cannot give a file away.
    #[cfg(all(test, unix))]
    pub(crate) fn strangers() -> Self {
        Self {
            me: u32::MAX - 2,
            workspace: Some(u32::MAX - 3),
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn root_this_user_and_the_workspaces_owner_are_heard_and_nobody_else() {
        let owners = Owners {
            me: 501,
            workspace: Some(1000),
        };
        assert!([0, 501, 1000].into_iter().all(|uid| owners.are(uid)));
        assert!(![502, 65_534].into_iter().any(|uid| owners.are(uid)));
        let unknown = Owners {
            me: 501,
            workspace: None,
        };
        assert!(!unknown.are(1000));
    }
}
