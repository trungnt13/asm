use codex_protocol::permissions::FileSystemSandboxPolicy;
use codex_protocol::permissions::ResolvedFileSystemPermissions;
use codex_utils_absolute_path::AbsolutePathBuf;
#[cfg(windows)]
use std::time::Instant;

/// Resolve split filesystem `None` read entries into concrete Windows ACL targets.
///
/// Windows ACLs do not understand Codex filesystem glob patterns directly. Exact
/// unreadable roots can be passed through as-is, including paths that do not
/// exist yet. Glob entries are snapshot-expanded to the files/directories that
/// already exist under their literal scan root. Directory links below that root
/// are not traversed; explicitly linked scan roots are followed. Future exact
/// paths are materialized later before the deny ACE is applied.
pub fn resolve_windows_deny_read_paths(
    file_system_sandbox_policy: &FileSystemSandboxPolicy,
    cwd: &AbsolutePathBuf,
) -> Result<Vec<AbsolutePathBuf>, String> {
    expand_deny_read_paths(
        &file_system_sandbox_policy.get_unreadable_roots_with_cwd(cwd),
        &file_system_sandbox_policy.get_unreadable_globs_with_cwd(cwd),
        file_system_sandbox_policy.glob_scan_max_depth,
        cwd,
    )
}

/// Expand the denies from an already resolved filesystem policy into Windows ACL targets.
pub fn expand_windows_deny_read_paths(
    permissions: &ResolvedFileSystemPermissions,
    cwd: &AbsolutePathBuf,
) -> Result<Vec<AbsolutePathBuf>, String> {
    expand_deny_read_paths(
        &permissions.unreadable_roots,
        &permissions.unreadable_globs,
        permissions.glob_scan_max_depth,
        cwd,
    )
}

fn expand_deny_read_paths(
    unreadable_roots: &[AbsolutePathBuf],
    unreadable_globs: &[String],
    glob_scan_max_depth: Option<usize>,
    cwd: &AbsolutePathBuf,
) -> Result<Vec<AbsolutePathBuf>, String> {
    #[cfg(windows)]
    let started = Instant::now();
    codex_file_system::expand_windows_deny_read_paths(
        unreadable_roots,
        unreadable_globs,
        glob_scan_max_depth,
        cwd,
        |roots| {
            #[cfg(windows)]
            {
                let elapsed_ms = started.elapsed().as_millis();
                let patterns = unreadable_globs.len();
                crate::log_runtime_note(&format!(
                    "MXC deny glob expansion elapsed_ms={elapsed_ms} patterns={patterns} roots={roots} glob_scan_max_depth={glob_scan_max_depth:?}"
                ));
            }
            #[cfg(not(windows))]
            let _ = roots;
        },
    )
}

#[cfg(test)]
#[path = "deny_read_resolver_access_tests.rs"]
mod access_tests;
