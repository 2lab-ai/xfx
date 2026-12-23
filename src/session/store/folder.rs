//! The folder a session works in, and what opening it from another one does
//! (`src/core/session/resume_folder.zig`, `vercel-labs/fx` v0.0.21).
//!
//! A session is a conversation about one folder: its paths, its instructions
//! and its commands are about that one. Opened from another, the next edit of
//! an old plan would land in a repository nobody meant, and in full access
//! without a question. So a session whose own folder still exists is opened
//! elsewhere only when the person says so.

use std::fs;
use std::io;
use std::path::Path;

use super::workspace_key;

/// What a resume does with a session that works in another folder, while that
/// folder exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Elsewhere {
    /// Refuse it, with nothing written ([`super::SessionError::OtherFolder`]).
    Refuse,
    /// Open it here: the person was asked.
    OpenHere,
}

/// Where a session that worked in one folder stands to another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Standing {
    /// The same folder, by whatever name.
    Here,
    /// Another, which exists.
    Elsewhere,
    /// Another, which is no folder any more.
    Gone,
}

/// Where `saved`, a session's folder, stands to `here` (`choose`): by the
/// folders' real paths, so a link to a folder is that folder. One that cannot
/// be looked at exists as far as anyone can say, so it is asked about.
pub(super) fn standing(saved: &str, here: &Path) -> Standing {
    if saved == workspace_key(here) {
        return Standing::Here;
    }
    match fs::canonicalize(saved) {
        Ok(real) if fs::canonicalize(here).is_ok_and(|here| here == real) => Standing::Here,
        Ok(real) if real.is_dir() => Standing::Elsewhere,
        Ok(_) => Standing::Gone,
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Standing::Gone
        }
        Err(_) => Standing::Elsewhere,
    }
}

/// A session a resume took from its own folder to another one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Moved {
    pub from: String,
    pub to: String,
    /// Whether the folder it left is no more.
    pub gone: bool,
}

impl Moved {
    /// What the person is told of it, in fx's words (`writeGone`,
    /// `writeMoved`). The paths are a file's words, so neither can command a
    /// terminal.
    pub fn sentence(&self) -> String {
        let [from, to] =
            [&self.from, &self.to].map(|path| crate::output::safe_one_line(path, usize::MAX));
        if self.gone {
            format!("{from} no longer exists \u{b7} this session now works in {to}")
        } else {
            format!("this session worked in {from} \u{b7} it now works in {to}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_stands_by_its_real_path_and_one_that_is_no_more_is_gone() {
        let root = tempfile::tempdir().expect("a folder");
        let [a, b] = ["a", "b"].map(|name| root.path().join(name));
        for folder in [&a, &b] {
            fs::create_dir(folder).expect("a folder");
        }
        let link = root.path().join("link");
        std::os::unix::fs::symlink(&a, &link).expect("a link");
        let of = |saved: &Path, here: &Path| standing(saved.to_str().unwrap(), here);
        assert_eq!(of(&a, &a), Standing::Here);
        assert_eq!(of(&link, &a), Standing::Here);
        assert_eq!(of(&a, &link), Standing::Here);
        assert_eq!(of(&a, &b), Standing::Elsewhere);
        // From a folder that is gone the session still has its own.
        assert_eq!(of(&a, &root.path().join("none")), Standing::Elsewhere);
        fs::remove_dir(&b).expect("removed");
        assert_eq!(of(&b, &a), Standing::Gone);
        assert_eq!(of(&b, &b), Standing::Here, "where it runs, gone or not");
        fs::write(&b, "a file").expect("a file");
        assert_eq!(of(&b, &a), Standing::Gone);
    }

    #[test]
    fn what_is_said_of_a_move_cannot_command_a_terminal() {
        let said = Moved {
            from: "/a\u{1b}[2J".to_string(),
            to: "/b".to_string(),
            gone: true,
        }
        .sentence();
        assert!(!said.contains('\u{1b}'), "{said:?}");
        assert!(said.ends_with("now works in /b"), "{said}");
    }
}
