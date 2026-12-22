//! Private, session-scoped unsubmitted composer drafts.

use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Draft {
    pub schema_version: u32,
    pub session_id: String,
    pub workspace_hash: String,
    pub content: String,
}

const SCHEMA_VERSION: u32 = 1;

fn workspace_hash(workspace: &Path) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(workspace.as_os_str().as_encoded_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub fn path(session_dir: &Path) -> PathBuf {
    session_dir.join("draft.json")
}

pub fn save(
    session_dir: &Path,
    session_id: &str,
    workspace: &Path,
    content: &str,
) -> io::Result<()> {
    let path = path(session_dir);
    let temp = session_dir.join(format!(".draft.{}.tmp", std::process::id()));
    let body = serde_json::to_vec(&Draft {
        schema_version: SCHEMA_VERSION,
        session_id: session_id.to_owned(),
        workspace_hash: workspace_hash(workspace),
        content: content.to_owned(),
    })?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    std::io::Write::write_all(&mut file, &body)?;
    file.sync_all()?;
    fs::rename(temp, path)?;
    Ok(())
}

pub fn load(session_dir: &Path, session_id: &str, workspace: &Path) -> io::Result<Option<String>> {
    let path = path(session_dir);
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let draft: Draft = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
    if draft.schema_version != SCHEMA_VERSION
        || draft.session_id != session_id
        || draft.workspace_hash != workspace_hash(workspace)
    {
        return Ok(None);
    }
    Ok(Some(draft.content))
}

pub fn remove(session_dir: &Path) -> io::Result<()> {
    match fs::remove_file(path(session_dir)) {
        Ok(()) | Err(_) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draft_is_atomic_private_and_rejects_a_workspace_mismatch() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        save(root.path(), "s1", &workspace, "unsent").unwrap();
        assert_eq!(
            load(root.path(), "s1", &workspace).unwrap().as_deref(),
            Some("unsent")
        );
        assert_eq!(load(root.path(), "s2", &workspace).unwrap(), None);
        assert_eq!(load(root.path(), "s1", root.path()).unwrap(), None);
        let mode = fs::metadata(path(root.path())).unwrap().permissions();
        #[cfg(unix)]
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(&mode) & 0o777,
            0o600
        );
    }
}
