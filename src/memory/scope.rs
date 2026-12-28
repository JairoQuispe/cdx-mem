use super::model::{MemoryError, Result};
use serde::Serialize;
use std::path::{Path, PathBuf};

/// Scope is resolved from the trusted connection's directory, never from a
/// project name or remote supplied in an MCP tool argument.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Scope {
    id: String,
    root: PathBuf,
}

impl Scope {
    pub fn resolve(directory: &Path) -> Result<Self> {
        let directory = directory
            .canonicalize()
            .map_err(|_| MemoryError::ScopeUnavailable)?;
        if !directory.is_dir() {
            return Err(MemoryError::ScopeUnavailable);
        }
        // A worktree has its own .git file. Stop at that directory instead of
        // following its gitdir into another checkout. Non-Git scopes use cwd.
        let root = directory
            .ancestors()
            .find(|ancestor| ancestor.join(".git").exists())
            .unwrap_or(&directory)
            .to_owned();
        Ok(Self {
            id: project_id(&root)?,
            root,
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn policy(&self) -> &'static str {
        "canonical_worktree"
    }
}

fn hash_project_identity(domain: &[u8], identity: &[u8]) -> String {
    let mut hash = blake3::Hasher::new();
    hash.update(domain);
    hash.update(identity);
    format!("prj_{}", &hash.finalize().to_hex()[..32])
}

#[cfg(not(windows))]
fn project_id(root: &Path) -> Result<String> {
    Ok(hash_project_identity(
        b"codex-memory/canonical-worktree/v1\0",
        root.to_string_lossy().as_bytes(),
    ))
}

#[cfg(windows)]
fn project_id(root: &Path) -> Result<String> {
    let (volume, file_id) = windows_directory_identity(root)?;
    Ok(windows_project_id(volume, &file_id))
}

#[cfg(windows)]
fn windows_project_id(volume: u64, file_id: &[u8; 16]) -> String {
    // File IDs are binary, not case-foldable path text. A separate domain also
    // keeps these IDs distinct from the previous path-based Windows scheme.
    let mut identity = [0; 24];
    identity[..8].copy_from_slice(&volume.to_le_bytes());
    identity[8..].copy_from_slice(file_id);
    hash_project_identity(b"codex-memory/windows-directory-file-id/v2\0", &identity)
}

#[cfg(windows)]
fn windows_directory_identity(root: &Path) -> Result<(u64, [u8; 16])> {
    use std::fs::OpenOptions;
    use std::mem::{MaybeUninit, size_of};
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_INFO, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, FileIdInfo, GetFileInformationByHandleEx,
    };

    let handle = OpenOptions::new()
        .read(true)
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(root)
        .map_err(|_| MemoryError::ScopeUnavailable)?;
    let mut info = MaybeUninit::<FILE_ID_INFO>::uninit();
    // SAFETY: handle stays open through the call, and info is a writable buffer
    // of the exact FILE_ID_INFO size required for FileIdInfo.
    let succeeded = unsafe {
        GetFileInformationByHandleEx(
            handle.as_raw_handle(),
            FileIdInfo,
            info.as_mut_ptr().cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if succeeded == 0 {
        // Never fall back to lowercased path text: case-sensitive directories
        // may contain distinct roots whose names differ only in case.
        return Err(MemoryError::ScopeUnavailable);
    }
    // SAFETY: the successful FileIdInfo call initialized the complete buffer.
    let info = unsafe { info.assume_init() };
    Ok((info.VolumeSerialNumber, info.FileId.Identifier))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn git_children_share_scope_but_worktrees_and_copies_do_not() {
        let temporary = tempdir().unwrap();
        let first = temporary.path().join("first");
        let second = temporary.path().join("second");
        let worktree = temporary.path().join("worktree");
        fs::create_dir_all(first.join(".git")).unwrap();
        fs::create_dir_all(first.join("nested/deep")).unwrap();
        fs::create_dir_all(second.join(".git")).unwrap();
        fs::create_dir_all(&worktree).unwrap();
        fs::write(
            worktree.join(".git"),
            "gitdir: ../first/.git/worktrees/worktree",
        )
        .unwrap();
        let scope = Scope::resolve(&first).unwrap();
        assert_eq!(scope, Scope::resolve(&first.join("nested/deep")).unwrap());
        assert_ne!(scope.id(), Scope::resolve(&second).unwrap().id());
        assert_ne!(scope.id(), Scope::resolve(&worktree).unwrap().id());
    }

    #[test]
    fn absent_paths_and_files_do_not_create_a_scope() {
        let temporary = tempdir().unwrap();
        let file = temporary.path().join("file.txt");
        fs::write(&file, "visible").unwrap();
        assert!(Scope::resolve(&file).is_err());
        assert!(Scope::resolve(&temporary.path().join("missing")).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn windows_case_does_not_create_another_project() {
        let temporary = tempdir().unwrap();
        let path = temporary.path().to_string_lossy();
        assert_eq!(
            Scope::resolve(temporary.path()).unwrap().id(),
            Scope::resolve(Path::new(&path.to_uppercase()))
                .unwrap()
                .id()
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_identity_survives_rename_but_not_a_replacement_at_the_old_path() {
        let temporary = tempdir().unwrap();
        let original = temporary.path().join("original");
        let renamed = temporary.path().join("renamed");
        fs::create_dir_all(original.join(".git")).unwrap();
        let original_scope = Scope::resolve(&original).unwrap();
        fs::rename(&original, &renamed).unwrap();
        let renamed_scope = Scope::resolve(&renamed).unwrap();
        assert_eq!(original_scope.id(), renamed_scope.id());
        assert_ne!(original_scope.root(), renamed_scope.root());

        // Keep the original directory alive at its new name, so the new root
        // cannot reuse its identity even if the filesystem recycles file IDs.
        fs::create_dir_all(original.join(".git")).unwrap();
        assert_ne!(original_scope.id(), Scope::resolve(&original).unwrap().id());
    }

    #[cfg(windows)]
    #[test]
    fn windows_binary_identity_preserves_case_like_bytes_and_volume() {
        let file_id = [b'A'; 16];
        assert_eq!(
            windows_project_id(7, &file_id),
            windows_project_id(7, &file_id)
        );
        assert_ne!(
            windows_project_id(7, &file_id),
            windows_project_id(7, &[b'a'; 16])
        );
        assert_ne!(
            windows_project_id(7, &file_id),
            windows_project_id(8, &file_id)
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_identity_failure_has_no_path_fallback() {
        let temporary = tempdir().unwrap();
        assert!(windows_directory_identity(&temporary.path().join("missing")).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn windows_case_sensitive_siblings_have_distinct_scopes_when_supported() {
        use std::os::windows::process::CommandExt;
        use std::process::Command;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

        let temporary = tempdir().unwrap();
        let parent = temporary.path().join("case-sensitive-fixture");
        fs::create_dir(&parent).unwrap();
        let Some(system_root) = std::env::var_os("SystemRoot") else {
            eprintln!("case-sensitive fixture unavailable: SystemRoot is missing");
            return;
        };
        // Only this disposable directory changes. No global filesystem flag
        // or system configuration is modified, and TempDir removes it later.
        let enabled = Command::new(Path::new(&system_root).join("System32/fsutil.exe"))
            .args(["file", "setCaseSensitiveInfo"])
            .arg(&parent)
            .arg("enable")
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        if !matches!(enabled, Ok(ref output) if output.status.success()) {
            eprintln!("case-sensitive fixture unavailable: fsutil did not enable it on this host");
            return;
        }

        let upper = parent.join("Repo");
        let lower = parent.join("repo");
        fs::create_dir(&upper).unwrap();
        fs::create_dir(&lower).unwrap();
        fs::create_dir(upper.join(".git")).unwrap();
        fs::create_dir(lower.join(".git")).unwrap();
        let upper_scope = Scope::resolve(&upper).unwrap();
        let lower_scope = Scope::resolve(&lower).unwrap();
        assert_ne!(upper_scope.id(), lower_scope.id());
        assert_ne!(
            windows_directory_identity(upper_scope.root()).unwrap(),
            windows_directory_identity(lower_scope.root()).unwrap()
        );
        eprintln!("case-sensitive fixture verified: Repo and repo remain distinct");
    }
}
