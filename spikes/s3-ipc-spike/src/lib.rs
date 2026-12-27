use std::fs;
use std::path::{Path, PathBuf};

pub const MAX_FRAME_LEN: usize = 64 * 1024;
pub const PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, PartialEq, Eq)]
pub enum IpcError {
    FrameTooLarge(usize),
    UnsupportedVersion(u32),
    CommandForbidden,
    InvalidProfileId,
    PathTraversal,
    SymlinkEscape,
}

pub fn check_frame_len(len: usize) -> Result<(), IpcError> {
    if len > MAX_FRAME_LEN {
        return Err(IpcError::FrameTooLarge(len));
    }
    Ok(())
}

pub fn negotiate_version(client_min: u32, client_max: u32) -> Result<u32, IpcError> {
    if client_min <= PROTOCOL_VERSION && PROTOCOL_VERSION <= client_max {
        Ok(PROTOCOL_VERSION)
    } else {
        Err(IpcError::UnsupportedVersion(client_max))
    }
}

pub fn check_command_allowed(cmd: &str) -> Result<(), IpcError> {
    match cmd {
        "hello" | "status" | "apply_profile" | "set_takeover_mode" | "set_routing_mode"
        | "select_node" | "run_diagnostic" => Ok(()),
        _ => Err(IpcError::CommandForbidden),
    }
}

pub fn resolve_profile_path(root: &Path, profile_id: &str) -> Result<PathBuf, IpcError> {
    if profile_id.is_empty()
        || profile_id.contains('/')
        || profile_id.contains('\\')
        || profile_id.contains("..")
        || profile_id.contains('\0')
    {
        return Err(IpcError::InvalidProfileId);
    }

    let candidate = root.join(format!("{profile_id}.yaml"));
    let real_root = fs::canonicalize(root).map_err(|_| IpcError::PathTraversal)?;

    if candidate.is_symlink() {
        let real_target = fs::canonicalize(&candidate).map_err(|_| IpcError::SymlinkEscape)?;
        if !real_target.starts_with(&real_root) {
            return Err(IpcError::SymlinkEscape);
        }
        return Ok(real_target);
    }

    let real_target = fs::canonicalize(&candidate).map_err(|_| IpcError::PathTraversal)?;
    if !real_target.starts_with(&real_root) {
        return Err(IpcError::PathTraversal);
    }
    Ok(real_target)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;

    #[test]
    fn frame_limit_enforced() {
        assert_eq!(check_frame_len(128), Ok(()));
        assert_eq!(check_frame_len(MAX_FRAME_LEN), Ok(()));
        assert_eq!(
            check_frame_len(MAX_FRAME_LEN + 1),
            Err(IpcError::FrameTooLarge(MAX_FRAME_LEN + 1))
        );
    }

    #[test]
    fn version_negotiation() {
        assert_eq!(negotiate_version(1, 2), Ok(1));
        assert_eq!(negotiate_version(2, 3), Err(IpcError::UnsupportedVersion(3)));
    }

    #[test]
    fn forbids_raw_and_shell_commands() {
        assert_eq!(check_command_allowed("hello"), Ok(()));
        assert_eq!(check_command_allowed("set_takeover_mode"), Ok(()));
        assert_eq!(check_command_allowed("core.raw"), Err(IpcError::CommandForbidden));
        assert_eq!(check_command_allowed("exec"), Err(IpcError::CommandForbidden));
    }

    #[test]
    fn rejects_traversal_and_symlink_escape() {
        let dir = std::env::temp_dir().join(format!("cpclash-s3-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let good = dir.join("default.yaml");
        fs::write(&good, "mixed-port: 7890\n").unwrap();

        assert!(resolve_profile_path(&dir, "default").is_ok());
        assert_eq!(
            resolve_profile_path(&dir, "../../etc/passwd"),
            Err(IpcError::InvalidProfileId)
        );
        assert_eq!(
            resolve_profile_path(&dir, "sub/default"),
            Err(IpcError::InvalidProfileId)
        );

        #[cfg(unix)]
        {
            let bad_link = dir.join("escape.yaml");
            symlink("/etc/passwd", &bad_link).unwrap();
            assert_eq!(
                resolve_profile_path(&dir, "escape"),
                Err(IpcError::SymlinkEscape)
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
