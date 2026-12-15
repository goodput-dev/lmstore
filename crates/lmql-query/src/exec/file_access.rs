//! Which local files `csv(...)`, `parquet(...)` and `vortex(...)` may read.

use lmql_core::{Error, Result};
use std::path::{Path, PathBuf};

/// The files a query's file sources (`from csv('...')`, `parquet(...)`,
/// `vortex(...)`) may open.
///
/// Local use (`lmstore query`, an embedded [`crate::QueryExecutor`]) reads
/// any file the process can ([`FileSourcePolicy::Unrestricted`], the
/// default of [`super::ExecutionContext::new`]). The server disables file
/// sources unless it is given base directories, and then only reads files
/// inside them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum FileSourcePolicy {
    /// Any path the process can read.
    #[default]
    Unrestricted,
    /// No file sources at all.
    Disabled,
    /// Only files inside these directories (canonical paths). A relative
    /// path is taken relative to the first one.
    Roots(Vec<PathBuf>),
}

impl FileSourcePolicy {
    /// Allow files inside `roots` only; no roots disables file sources.
    /// Each root must be an existing directory; it is canonicalized so
    /// that symlinks and `..` in it do not matter.
    pub fn with_roots<P: AsRef<Path>>(roots: impl IntoIterator<Item = P>) -> Result<Self> {
        let mut canonical = Vec::new();
        for root in roots {
            let root = root.as_ref();
            let resolved = std::fs::canonicalize(root).map_err(|e| {
                Error::Config(format!(
                    "file source root {} cannot be opened: {}",
                    root.display(),
                    e
                ))
            })?;
            if !resolved.is_dir() {
                return Err(Error::Config(format!(
                    "file source root {} is not a directory",
                    root.display()
                )));
            }
            canonical.push(resolved);
        }
        Ok(if canonical.is_empty() {
            Self::Disabled
        } else {
            Self::Roots(canonical)
        })
    }

    /// The path a file source opens for `requested`, or `PermissionDenied`
    /// if this policy does not allow it. Under [`FileSourcePolicy::Roots`]
    /// the result is the canonical path (symlinks and `..` resolved), so
    /// what is checked is what gets opened.
    pub fn resolve(&self, requested: &str) -> Result<String> {
        let roots = match self {
            Self::Unrestricted => return Ok(requested.to_string()),
            Self::Disabled => {
                return Err(Error::PermissionDenied {
                    reason: "file sources (csv, parquet, vortex) are disabled on this \
                             server; set query.file_source_roots (--file-source-root) \
                             to allow reading files in given directories"
                        .to_string(),
                })
            }
            Self::Roots(roots) => roots,
        };
        let denied = || Error::PermissionDenied {
            reason: format!(
                "file source {:?} is not a readable file inside the allowed directories",
                requested
            ),
        };
        if requested.is_empty() || requested.contains('\0') || has_url_scheme(requested) {
            return Err(denied());
        }
        let path = Path::new(requested);
        let joined = if path.is_absolute() {
            path.to_path_buf()
        } else {
            roots[0].join(path)
        };
        // Canonicalizing resolves `..` and every symlink, so the prefix
        // check below sees the file that will really be opened. A missing
        // file gets the same answer as one outside the roots.
        let canonical = std::fs::canonicalize(&joined).map_err(|_| denied())?;
        if !canonical.is_file() || !roots.iter().any(|root| canonical.starts_with(root)) {
            return Err(denied());
        }
        canonical
            .into_os_string()
            .into_string()
            .map_err(|_| denied())
    }
}

/// Whether `s` starts with a URL scheme (`file:`, `http://`, `s3://`...).
/// A single letter before the colon is a Windows drive, not a scheme.
fn has_url_scheme(s: &str) -> bool {
    if s.contains("://") {
        return true;
    }
    match s.split_once(':') {
        Some((scheme, _)) => {
            scheme.len() > 1
                && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_denied(r: Result<String>) -> bool {
        matches!(r, Err(Error::PermissionDenied { .. }))
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
        outside: PathBuf,
        policy: FileSourcePolicy,
    }

    /// `<tmp>/root/data.csv`, `<tmp>/root/sub/nested.csv` and
    /// `<tmp>/secret.txt` outside the root.
    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("data.csv"), "a\n1\n").unwrap();
        std::fs::write(root.join("sub").join("nested.csv"), "a\n2\n").unwrap();
        let outside = dir.path().join("secret.txt");
        std::fs::write(&outside, "secret\n").unwrap();
        let policy = FileSourcePolicy::with_roots([&root]).unwrap();
        let root = std::fs::canonicalize(root).unwrap();
        let outside = std::fs::canonicalize(outside).unwrap();
        Fixture {
            _dir: dir,
            root,
            outside,
            policy,
        }
    }

    #[test]
    fn no_roots_disables_file_sources() {
        let none: [&str; 0] = [];
        let policy = FileSourcePolicy::with_roots(none).unwrap();
        assert_eq!(policy, FileSourcePolicy::Disabled);
        assert!(is_denied(policy.resolve("/etc/passwd")));
        assert!(is_denied(policy.resolve("data.csv")));
    }

    #[test]
    fn unrestricted_passes_paths_through() {
        assert_eq!(
            FileSourcePolicy::Unrestricted.resolve("x/y.csv").unwrap(),
            "x/y.csv"
        );
    }

    #[test]
    fn missing_root_is_a_config_error() {
        let dir = tempfile::tempdir().unwrap();
        let err = FileSourcePolicy::with_roots([dir.path().join("nope")]).unwrap_err();
        assert!(matches!(err, Error::Config(_)), "{err:?}");
    }

    #[test]
    fn files_inside_the_root_are_allowed() {
        let f = fixture();
        let expect = f.root.join("data.csv").to_string_lossy().into_owned();
        assert_eq!(f.policy.resolve("data.csv").unwrap(), expect);
        assert_eq!(f.policy.resolve(&expect).unwrap(), expect);
        assert_eq!(
            f.policy.resolve("sub/nested.csv").unwrap(),
            f.root.join("sub/nested.csv").to_string_lossy()
        );
        // `..` that stays inside the root is fine
        assert_eq!(f.policy.resolve("sub/../data.csv").unwrap(), expect);
    }

    #[test]
    fn traversal_out_of_the_root_is_denied() {
        let f = fixture();
        assert!(is_denied(f.policy.resolve("../secret.txt")));
        assert!(is_denied(f.policy.resolve("sub/../../secret.txt")));
        let via_root = format!("{}/../secret.txt", f.root.display());
        assert!(is_denied(f.policy.resolve(&via_root)));
    }

    #[test]
    fn absolute_paths_outside_the_root_are_denied() {
        let f = fixture();
        assert!(is_denied(f.policy.resolve(&f.outside.to_string_lossy())));
        assert!(is_denied(f.policy.resolve("/etc/passwd")));
        // A sibling directory sharing the root's name as a prefix
        let sibling = format!("{}-other/x.csv", f.root.display());
        assert!(is_denied(f.policy.resolve(&sibling)));
        // Directories and missing files are refused with the same error
        assert!(is_denied(f.policy.resolve(&f.root.to_string_lossy())));
        assert!(is_denied(f.policy.resolve("missing.csv")));
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_escaping_the_root_are_denied() {
        let f = fixture();
        std::os::unix::fs::symlink(&f.outside, f.root.join("link.csv")).unwrap();
        std::os::unix::fs::symlink(f.outside.parent().unwrap(), f.root.join("up")).unwrap();
        assert!(is_denied(f.policy.resolve("link.csv")));
        assert!(is_denied(f.policy.resolve("up/secret.txt")));
        // A symlink pointing inside the root is fine
        std::os::unix::fs::symlink(f.root.join("data.csv"), f.root.join("alias.csv")).unwrap();
        assert_eq!(
            f.policy.resolve("alias.csv").unwrap(),
            f.root.join("data.csv").to_string_lossy()
        );
    }

    #[test]
    fn urls_and_schemes_are_denied() {
        let f = fixture();
        for p in [
            "file:///etc/passwd",
            "file:data.csv",
            "http://example.com/x.csv",
            "s3://bucket/x.parquet",
            "",
            "data.csv\0",
        ] {
            assert!(is_denied(f.policy.resolve(p)), "{p:?}");
        }
        assert!(!has_url_scheme("C:\\data\\x.csv"));
    }
}
