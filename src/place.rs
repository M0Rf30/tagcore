//! Library placement: moving files to the paths a naming script rendered for them.
//!
//! Policy: a destination that exists is settled by a [`ConflictPolicy`]; a file that renders to
//! a destination an earlier file of the same batch took is always renamed, so the files of one
//! release never replace each other. A run is safe to repeat after an interruption: a file whose
//! source is gone but whose destination exists counts as placed, and a destination that is a
//! byte-for-byte copy of the source (a copy interrupted before the source was removed) is not
//! duplicated.

use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

/// What to do when the destination file exists.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ConflictPolicy {
    /// Adds ` (1)`, ` (2)`, … to the new file's name.
    #[default]
    Rename,
    /// Replaces the existing file.
    Overwrite,
    /// Leaves the existing file and drops the new one.
    Skip,
}

/// Where a file goes: the folder, the name without extension, the extension.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    folder: PathBuf,
    stem: String,
    ext: String,
}

impl Target {
    /// `library_dir/relative.ext`; a `relative` without a file name is called `untitled`.
    #[must_use]
    pub fn new(library_dir: &Path, relative: &Path, ext: &str) -> Self {
        let stem = relative.file_name().map_or_else(
            || "untitled".to_owned(),
            |name| name.to_string_lossy().into_owned(),
        );
        Self {
            folder: relative.parent().map_or_else(
                || library_dir.to_path_buf(),
                |parent| library_dir.join(parent),
            ),
            stem,
            ext: ext.to_owned(),
        }
    }

    /// The path, with ` (n)` before the extension for `n` above zero.
    #[must_use]
    pub fn numbered(&self, n: u32) -> PathBuf {
        let mut name = self.stem.clone();
        if n > 0 {
            name.push_str(&format!(" ({n})"));
        }
        if !self.ext.is_empty() {
            name.push('.');
            name.push_str(&self.ext);
        }
        self.folder.join(name)
    }
}

/// Where the files of a [`place_all`] call went so far, by position in the list.
#[derive(Debug, Default)]
pub struct Placed(Vec<Option<Option<PathBuf>>>);

/// Places each `(source, target)` in order; for each, the path it landed at, `None` when
/// `Skip` left it out. `placed` keeps what each file did, so calling it again with the same
/// items and `placed` after a failure reports the path every earlier file really landed at,
/// numbered or not, and does not touch them again.
///
/// # Errors
/// A message, worded for the user, when a file is missing or cannot be moved.
pub fn place_all(
    items: &[(PathBuf, Target)],
    policy: ConflictPolicy,
    placed: &mut Placed,
) -> Result<Vec<Option<PathBuf>>, String> {
    placed.0.resize(items.len(), None);
    let mut landed = Vec::with_capacity(items.len());
    // What this call put in the library, for the files after.
    let mut taken: HashSet<PathBuf> = HashSet::new();
    for ((source, target), slot) in items.iter().zip(placed.0.iter_mut()) {
        let result = match slot {
            Some(done) => done.clone(),
            None => {
                let result = place(source, target, policy, &taken)?;
                *slot = Some(result.clone());
                result
            }
        };
        taken.extend(result.clone());
        landed.push(result);
    }
    Ok(landed)
}

/// Puts one file in place; the path it landed at, `None` when it was skipped. `taken` are
/// the destinations the files before it in the same batch took.
///
/// # Errors
/// A message when the source is missing and the destination absent, or a move fails.
pub fn place(
    source: &Path,
    target: &Target,
    policy: ConflictPolicy,
    taken: &HashSet<PathBuf>,
) -> Result<Option<PathBuf>, String> {
    let wanted = target.numbered(0);
    if !present(source) {
        // An earlier run moved it.
        return if present(&wanted) {
            Ok(Some(wanted))
        } else {
            Err(format!("{} is missing", source.display()))
        };
    }
    fs::create_dir_all(&target.folder)
        .map_err(|error| format!("cannot create {}: {error}", target.folder.display()))?;

    let destination = if present(&wanted) {
        if same_file(source, &wanted) {
            // Already in place.
            return Ok(Some(wanted));
        }
        if same_bytes(source, &wanted) {
            remove(source)?;
            return Ok(Some(wanted));
        }
        match if taken.contains(&wanted) {
            ConflictPolicy::Rename
        } else {
            policy
        } {
            ConflictPolicy::Skip => {
                remove(source)?;
                return Ok(None);
            }
            ConflictPolicy::Overwrite => wanted,
            ConflictPolicy::Rename => {
                let mut free = None;
                for n in 1.. {
                    let path = target.numbered(n);
                    if !present(&path) {
                        free = Some(path);
                        break;
                    }
                    if same_bytes(source, &path) {
                        remove(source)?;
                        return Ok(Some(path));
                    }
                }
                free.ok_or_else(|| format!("no free name for {}", wanted.display()))?
            }
        }
    } else {
        wanted
    };
    relocate(source, &destination)?;
    Ok(Some(destination))
}

/// Renames, or copies next to the destination (as a hidden `.<name>.part`) and renames that
/// when the file systems differ, then removes the source.
///
/// # Errors
/// A message when the file cannot be moved; nothing half-written stays at the destination.
pub fn relocate(source: &Path, destination: &Path) -> Result<(), String> {
    if fs::rename(source, destination).is_ok() {
        return Ok(());
    }
    let name = destination
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    let temporary = destination.with_file_name(format!(".{name}.part"));
    copy_contents(source, &temporary)
        .and_then(|()| fs::rename(&temporary, destination))
        .map_err(|error| {
            let _ = fs::remove_file(&temporary);
            format!(
                "cannot move {} to {}: {error}",
                source.display(),
                destination.display()
            )
        })?;
    remove(source)
}

/// Copies the bytes only. `fs::copy` also copies the permission bits, which a network share
/// mounted with a forced owner (CIFS `uid=`) refuses with `EPERM` to anyone but that owner;
/// the library's own defaults (umask, mount options) are what the file should get anyway.
///
/// # Errors
/// Any I/O error of opening, writing or syncing.
pub fn copy_contents(source: &Path, destination: &Path) -> std::io::Result<()> {
    let mut from = fs::File::open(source)?;
    let mut to = fs::File::create(destination)?;
    std::io::copy(&mut from, &mut to)?;
    to.sync_all()
}

fn remove(path: &Path) -> Result<(), String> {
    fs::remove_file(path).map_err(|error| format!("cannot remove {}: {error}", path.display()))
}

/// Whether something is at `path` (a dangling link counts).
fn present(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Whether both files hold the same bytes (`false` when either cannot be read).
#[must_use]
pub fn same_bytes(a: &Path, b: &Path) -> bool {
    fn compare(a: &Path, b: &Path) -> std::io::Result<bool> {
        let (mut a, mut b) = (fs::File::open(a)?, fs::File::open(b)?);
        if a.metadata()?.len() != b.metadata()?.len() {
            return Ok(false);
        }
        let (mut left, mut right) = (vec![0_u8; 64 * 1024], vec![0_u8; 64 * 1024]);
        loop {
            let read = a.read(&mut left)?;
            if read == 0 {
                return Ok(true);
            }
            b.read_exact(right.get_mut(..read).unwrap_or_default())?;
            if left.get(..read) != right.get(..read) {
                return Ok(false);
            }
        }
    }
    compare(a, b).unwrap_or(false)
}

/// The file's extension, lowercase, letters and digits only.
#[must_use]
pub fn file_extension(path: &Path) -> String {
    path.extension()
        .map(|ext| {
            ext.to_string_lossy()
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .collect::<String>()
                .to_ascii_lowercase()
        })
        .unwrap_or_default()
}

/// The deepest folder that holds all the files.
#[must_use]
pub fn common_dir(files: &[PathBuf]) -> Option<PathBuf> {
    let mut parents = files.iter().filter_map(|file| file.parent());
    let mut common = parents.next()?.to_path_buf();
    for parent in parents {
        while !parent.starts_with(&common) {
            if !common.pop() {
                break;
            }
        }
    }
    Some(common)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    struct Root(PathBuf);

    impl Root {
        fn new() -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let path = std::env::temp_dir().join(format!(
                "tagcore-place-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(path.join("staging")).unwrap();
            Self(path)
        }
        fn staging(&self) -> PathBuf {
            self.0.join("staging")
        }
        fn library(&self) -> PathBuf {
            self.0.join("library")
        }
    }

    impl Drop for Root {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn staged(dir: &Path, name: &str, content: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, content).unwrap();
        path
    }

    fn target(library: &Path, relative: &str) -> Target {
        Target::new(library, Path::new(relative), "flac")
    }

    fn run(
        items: &[(PathBuf, Target)],
        policy: ConflictPolicy,
    ) -> Result<Vec<Option<PathBuf>>, String> {
        place_all(items, policy, &mut Placed::default())
    }

    #[test]
    fn target_numbers_before_the_extension() {
        let t = Target::new(Path::new("/lib"), Path::new("A/B/01 T"), "flac");
        assert_eq!(t.numbered(0), Path::new("/lib/A/B/01 T.flac"));
        assert_eq!(t.numbered(2), Path::new("/lib/A/B/01 T (2).flac"));
        let bare = Target::new(Path::new("/lib"), Path::new("T"), "");
        assert_eq!(bare.numbered(1), Path::new("/lib/T (1)"));
        let nameless = Target::new(Path::new("/lib"), Path::new(""), "mp3");
        assert_eq!(nameless.numbered(0), Path::new("/lib/untitled.mp3"));
    }

    #[test]
    fn moves_into_the_named_folders() {
        let root = Root::new();
        let (staging, library) = (root.staging(), root.library());
        let one = staged(&staging, "a.flac", "one");
        let landed = run(
            &[(one.clone(), target(&library, "A/B/01 First"))],
            ConflictPolicy::Rename,
        )
        .unwrap();
        let path = library.join("A/B/01 First.flac");
        assert_eq!(landed, [Some(path.clone())]);
        assert_eq!(fs::read_to_string(path).unwrap(), "one");
        assert!(!one.exists());
    }

    #[test]
    fn rename_numbers_the_new_file() {
        let root = Root::new();
        let (staging, library) = (root.staging(), root.library());
        let t = || target(&library, "A/01 T");
        run(
            &[(staged(&staging, "a.flac", "old"), t())],
            ConflictPolicy::Rename,
        )
        .unwrap();
        let landed = run(
            &[
                (staged(&staging, "b.flac", "new"), t()),
                (staged(&staging, "c.flac", "newer"), t()),
            ],
            ConflictPolicy::Rename,
        )
        .unwrap();
        let dir = library.join("A");
        assert_eq!(
            landed,
            [
                Some(dir.join("01 T (1).flac")),
                Some(dir.join("01 T (2).flac"))
            ]
        );
        assert_eq!(fs::read_to_string(dir.join("01 T.flac")).unwrap(), "old");
        assert_eq!(
            fs::read_to_string(dir.join("01 T (1).flac")).unwrap(),
            "new"
        );
    }

    #[test]
    fn overwrite_replaces() {
        let root = Root::new();
        let (staging, library) = (root.staging(), root.library());
        let t = || target(&library, "A/01 T");
        run(
            &[(staged(&staging, "a.flac", "old"), t())],
            ConflictPolicy::Overwrite,
        )
        .unwrap();
        let second = staged(&staging, "b.flac", "new");
        let landed = run(&[(second.clone(), t())], ConflictPolicy::Overwrite).unwrap();
        let path = library.join("A/01 T.flac");
        assert_eq!(landed, [Some(path.clone())]);
        assert_eq!(fs::read_to_string(path).unwrap(), "new");
        assert!(!second.exists());
        assert_eq!(fs::read_dir(library.join("A")).unwrap().count(), 1);
    }

    #[test]
    fn skip_keeps_the_library_file_and_deletes_the_staged_one() {
        let root = Root::new();
        let (staging, library) = (root.staging(), root.library());
        run(
            &[(
                staged(&staging, "a.flac", "old"),
                target(&library, "A/01 T"),
            )],
            ConflictPolicy::Skip,
        )
        .unwrap();
        let second = staged(&staging, "b.flac", "new");
        let other = staged(&staging, "c.flac", "other");
        let landed = run(
            &[
                (second.clone(), target(&library, "A/01 T")),
                (other, target(&library, "A/02 U")),
            ],
            ConflictPolicy::Skip,
        )
        .unwrap();
        let dir = library.join("A");
        assert_eq!(landed, [None, Some(dir.join("02 U.flac"))]);
        assert_eq!(fs::read_to_string(dir.join("01 T.flac")).unwrap(), "old");
        assert!(!second.exists());
    }

    #[test]
    fn files_of_one_batch_never_replace_each_other() {
        for policy in [
            ConflictPolicy::Overwrite,
            ConflictPolicy::Skip,
            ConflictPolicy::Rename,
        ] {
            let root = Root::new();
            let (staging, library) = (root.staging(), root.library());
            let landed = run(
                &[
                    (
                        staged(&staging, "a.flac", "one"),
                        target(&library, "A/01 T"),
                    ),
                    (
                        staged(&staging, "b.flac", "two"),
                        target(&library, "A/01 T"),
                    ),
                ],
                policy,
            )
            .unwrap();
            let dir = library.join("A");
            assert_eq!(
                landed,
                [Some(dir.join("01 T.flac")), Some(dir.join("01 T (1).flac"))]
            );
            assert_eq!(fs::read_to_string(dir.join("01 T.flac")).unwrap(), "one");
            assert_eq!(
                fs::read_to_string(dir.join("01 T (1).flac")).unwrap(),
                "two"
            );
        }
    }

    #[test]
    fn running_again_after_an_interruption_is_safe() {
        let root = Root::new();
        let (staging, library) = (root.staging(), root.library());
        let items = [
            (
                staged(&staging, "a.flac", "one"),
                target(&library, "A/01 A"),
            ),
            (
                staged(&staging, "b.flac", "two"),
                target(&library, "A/02 B"),
            ),
        ];
        let first = run(&items, ConflictPolicy::Rename).unwrap();
        // Sources gone, destinations there.
        assert_eq!(run(&items, ConflictPolicy::Rename).unwrap(), first);
        assert_eq!(fs::read_dir(library.join("A")).unwrap().count(), 2);

        // Only the first was moved before the interruption.
        let root = Root::new();
        let (staging, library) = (root.staging(), root.library());
        let items = [
            (
                staged(&staging, "a.flac", "one"),
                target(&library, "A/01 A"),
            ),
            (
                staged(&staging, "b.flac", "two"),
                target(&library, "A/02 B"),
            ),
        ];
        run(&items[..1], ConflictPolicy::Overwrite).unwrap();
        let resumed = run(&items, ConflictPolicy::Overwrite).unwrap();
        assert!(resumed.iter().all(Option::is_some));
        assert!(!items[1].0.exists());
        assert_eq!(
            fs::read_to_string(library.join("A/02 B.flac")).unwrap(),
            "two"
        );
    }

    #[test]
    #[cfg(unix)]
    fn the_copy_takes_the_librarys_permissions_not_the_downloads() {
        use std::os::unix::fs::PermissionsExt;

        let root = Root::new();
        let source = staged(&root.staging(), "a.flac", "bytes");
        fs::set_permissions(&source, fs::Permissions::from_mode(0o400)).unwrap();
        let destination = root.staging().join("copy.flac");
        copy_contents(&source, &destination).unwrap();
        assert_eq!(fs::read(&destination).unwrap(), b"bytes");
        let mode = fs::metadata(&destination).unwrap().permissions().mode();
        assert_ne!(mode & 0o200, 0, "mode {mode:o}");
    }

    #[test]
    fn relocate_leaves_no_part_file() {
        let root = Root::new();
        let source = staged(&root.staging(), "a.flac", "x");
        let destination = root.staging().join("b.flac");
        relocate(&source, &destination).unwrap();
        assert!(!source.exists());
        assert_eq!(fs::read(&destination).unwrap(), b"x");
        assert_eq!(fs::read_dir(root.staging()).unwrap().count(), 1);
    }

    #[test]
    fn an_identical_copy_is_not_duplicated_by_rename() {
        let root = Root::new();
        let (staging, library) = (root.staging(), root.library());
        run(
            &[(
                staged(&staging, "a.flac", "same"),
                target(&library, "A/01 T"),
            )],
            ConflictPolicy::Rename,
        )
        .unwrap();
        let leftover = staged(&staging, "a.flac", "same");
        let landed = run(
            &[(leftover.clone(), target(&library, "A/01 T"))],
            ConflictPolicy::Rename,
        )
        .unwrap();
        assert_eq!(landed, [Some(library.join("A/01 T.flac"))]);
        assert!(!leftover.exists());
        assert_eq!(fs::read_dir(library.join("A")).unwrap().count(), 1);
    }

    #[test]
    fn a_copy_left_by_a_crashed_run_counts() {
        // Renamed once already: the copy is at the numbered name.
        let root = Root::new();
        let (staging, library) = (root.staging(), root.library());
        let dir = library.join("A");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("01 T.flac"), "old").unwrap();
        fs::write(dir.join("01 T (1).flac"), "bytes").unwrap();
        let leftover = staged(&staging, "a.flac", "bytes");
        let landed = run(
            &[(leftover.clone(), target(&library, "A/01 T"))],
            ConflictPolicy::Rename,
        )
        .unwrap();
        assert_eq!(landed, [Some(dir.join("01 T (1).flac"))]);
        assert!(!leftover.exists());
        assert!(!dir.join("01 T (2).flac").exists());

        // Skip leaves a file alone that differs, but a finished copy is placed.
        let root = Root::new();
        let (staging, library) = (root.staging(), root.library());
        let dir = library.join("A");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("01 T.flac"), "bytes").unwrap();
        let leftover = staged(&staging, "a.flac", "bytes");
        let landed = run(
            &[(leftover.clone(), target(&library, "A/01 T"))],
            ConflictPolicy::Skip,
        )
        .unwrap();
        assert_eq!(landed, [Some(dir.join("01 T.flac"))]);
        assert!(!leftover.exists());
    }

    #[test]
    fn resuming_reports_where_files_really_landed() {
        let root = Root::new();
        let (staging, library) = (root.staging(), root.library());
        let dir = library.join("A");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("01 T.flac"), "old").unwrap();
        let items = [
            (
                staged(&staging, "a.flac", "one"),
                target(&library, "A/01 T"),
            ),
            (staging.join("missing.flac"), target(&library, "A/02 U")),
        ];
        let mut placed = Placed::default();
        let error = place_all(&items, ConflictPolicy::Rename, &mut placed).unwrap_err();
        assert!(error.contains("missing.flac"));
        assert!(dir.join("01 T (1).flac").is_file());

        staged(&staging, "missing.flac", "two");
        let landed = place_all(&items, ConflictPolicy::Rename, &mut placed).unwrap();
        assert_eq!(
            landed,
            [Some(dir.join("01 T (1).flac")), Some(dir.join("02 U.flac"))]
        );
    }

    #[test]
    fn a_missing_file_with_no_destination_is_an_error() {
        let root = Root::new();
        let error = run(
            &[(
                root.staging().join("gone.flac"),
                target(&root.library(), "A/01 T"),
            )],
            ConflictPolicy::Rename,
        )
        .unwrap_err();
        assert!(error.contains("gone.flac"));
    }

    #[test]
    fn a_file_already_in_place_is_left_alone() {
        let root = Root::new();
        let library = root.library();
        let dir = library.join("A");
        fs::create_dir_all(&dir).unwrap();
        let path = staged(&dir, "01 T.flac", "x");
        for policy in [
            ConflictPolicy::Rename,
            ConflictPolicy::Overwrite,
            ConflictPolicy::Skip,
        ] {
            let landed = run(&[(path.clone(), target(&library, "A/01 T"))], policy).unwrap();
            assert_eq!(landed, [Some(path.clone())]);
            assert_eq!(fs::read_to_string(&path).unwrap(), "x");
        }
    }

    #[test]
    fn extensions_are_lowercase_alphanumeric() {
        assert_eq!(file_extension(Path::new("a/B.FLAC")), "flac");
        assert_eq!(file_extension(Path::new("a/b.m-p3")), "mp3");
        assert_eq!(file_extension(Path::new("a/b")), "");
    }

    #[test]
    fn the_common_dir_is_the_deepest_shared_folder() {
        let files = [PathBuf::from("/l/A/B/CD1/x"), PathBuf::from("/l/A/B/CD2/y")];
        assert_eq!(common_dir(&files), Some(PathBuf::from("/l/A/B")));
        assert_eq!(common_dir(&files[..1]), Some(PathBuf::from("/l/A/B/CD1")));
        assert_eq!(common_dir(&[]), None);
    }
}
