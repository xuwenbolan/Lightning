//! Packing folders into a ZIP for upload and unpacking a received one.
//!
//! Both run on a blocking thread (`spawn_blocking`): they read and write files and compress.
//!
//! Unpacking treats the archive as hostile. Nothing it contains decides where a byte goes
//! outside the destination, how much is written, or whether an existing file is replaced:
//! see [`extract_zip_with_limits`].

use crate::place::{place_dir, place_file};
use crate::safe_path::{sanitize_relative_path, temp_sibling, NamePicker};
use crate::StorageError;
use chrono::{DateTime, Datelike, Local, Timelike};
use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;
use walkdir::WalkDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

/// Members at least this large are written with ZIP64 sizes. The format's 32-bit fields end
/// at 4 GiB, for the compressed size as well as the plain one; the margin covers a file that
/// is still growing while it is packed. Smaller members stay readable by tools without ZIP64.
const ZIP64_FROM_BYTES: u64 = 2 * 1024 * 1024 * 1024;

const COPY_BUFFER: usize = 256 * 1024;

/// What the caller of a pack can ask for while it runs.
#[derive(Default, Clone, Copy)]
pub struct PackControl<'a> {
    /// Set to stop the pack. It ends with an error and leaves no archive behind.
    pub cancel: Option<&'a AtomicBool>,
    /// Called with the number of source bytes read so far.
    pub progress: Option<&'a (dyn Fn(u64) + Sync)>,
}

/// What a finished pack contains.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PackSummary {
    /// Bytes of file content packed, before compression.
    pub bytes: u64,
    pub files: u32,
}

/// Pack one or more files/directories into a ZIP archive at `dest_zip`, preserving folder
/// trees. Returns the number of content bytes packed. On any failure the partial archive,
/// which holds plaintext, is removed.
pub fn pack_paths_to_zip(paths: &[PathBuf], dest_zip: &Path) -> Result<u64, StorageError> {
    pack_paths_to_zip_with(paths, dest_zip, PackControl::default()).map(|summary| summary.bytes)
}

/// [`pack_paths_to_zip`] with progress and a way to stop.
pub fn pack_paths_to_zip_with(
    paths: &[PathBuf],
    dest_zip: &Path,
    control: PackControl<'_>,
) -> Result<PackSummary, StorageError> {
    if let Some(parent) = dest_zip.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = File::create(dest_zip)?;
    let packed = pack_into(
        io::BufWriter::with_capacity(COPY_BUFFER, file),
        paths,
        control,
    );
    if packed.is_err() {
        let _ = std::fs::remove_file(dest_zip);
    }
    packed
}

/// The content bytes a pack of `paths` will read, for showing progress against. Counts
/// what [`pack_paths_to_zip`] packs: regular files, not links. What cannot be read counts
/// as nothing; the pack itself reports the error.
pub fn total_file_bytes(paths: &[PathBuf]) -> u64 {
    paths
        .iter()
        .flat_map(|root| WalkDir::new(root).into_iter().filter_map(Result::ok))
        .filter(|entry| entry.file_type().is_file())
        .filter_map(|entry| entry.metadata().ok())
        .map(|meta| meta.len())
        .sum()
}

fn pack_into<W: Write + Seek>(
    sink: W,
    paths: &[PathBuf],
    control: PackControl<'_>,
) -> Result<PackSummary, StorageError> {
    let mut writer = ZipWriter::new(sink);
    let mut summary = PackSummary { bytes: 0, files: 0 };
    let mut buffer = vec![0u8; COPY_BUFFER];
    let mut root_names = RootNames::default();

    for root in paths {
        let meta = std::fs::metadata(root)?;
        let root_name = root_names.claim(root, meta.is_dir());

        if meta.is_file() {
            add_file(
                &mut writer,
                &root_name,
                root,
                &meta,
                &mut buffer,
                &mut summary,
                control,
            )?;
        } else if meta.is_dir() {
            // The selected folder itself, so that an empty one still arrives as a folder.
            add_dir(&mut writer, &root_name, &meta)?;
            // Sorted, so the same tree always packs to the same archive layout.
            for entry in WalkDir::new(root).min_depth(1).sort_by_file_name() {
                let entry = entry.map_err(walk_error)?;
                let rel = entry
                    .path()
                    .strip_prefix(root)
                    .map_err(|e| StorageError::Zip(e.to_string()))?;
                let name = format!("{root_name}/{}", path_to_slash(rel));
                let file_type = entry.file_type();
                // Links are left out: following them could pack files from anywhere, and a
                // link entry means nothing on the receiving side.
                if file_type.is_dir() {
                    add_dir(&mut writer, &name, &entry.metadata().map_err(walk_error)?)?;
                } else if file_type.is_file() {
                    let meta = entry.metadata().map_err(walk_error)?;
                    add_file(
                        &mut writer,
                        &name,
                        entry.path(),
                        &meta,
                        &mut buffer,
                        &mut summary,
                        control,
                    )?;
                }
            }
        }
    }

    let mut finished = writer.finish().map_err(zip_write_error)?;
    finished.flush()?;
    Ok(summary)
}

fn add_dir<W: Write + Seek>(
    writer: &mut ZipWriter<W>,
    name: &str,
    meta: &std::fs::Metadata,
) -> Result<(), StorageError> {
    // 0755: a folder without the execute bit cannot be entered once a standard unzip
    // restores the mode.
    let options = SimpleFileOptions::default()
        .unix_permissions(0o755)
        .last_modified_time(zip_time(meta.modified().ok()));
    writer
        .add_directory(format!("{name}/"), options)
        .map_err(zip_write_error)
}

fn add_file<W: Write + Seek>(
    writer: &mut ZipWriter<W>,
    name: &str,
    source: &Path,
    meta: &std::fs::Metadata,
    buffer: &mut [u8],
    summary: &mut PackSummary,
    control: PackControl<'_>,
) -> Result<(), StorageError> {
    let options = SimpleFileOptions::default()
        .compression_method(compression_for(source))
        .unix_permissions(if is_executable(meta) { 0o755 } else { 0o644 })
        .last_modified_time(zip_time(meta.modified().ok()))
        .large_file(meta.len() >= ZIP64_FROM_BYTES);
    writer.start_file(name, options).map_err(zip_write_error)?;

    let mut file = File::open(source)?;
    loop {
        if control.cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(StorageError::Io(io::Error::new(
                io::ErrorKind::Interrupted,
                "packing was cancelled",
            )));
        }
        let n = file.read(buffer)?;
        if n == 0 {
            break;
        }
        writer.write_all(&buffer[..n])?;
        summary.bytes += n as u64;
        if let Some(progress) = control.progress {
            progress(summary.bytes);
        }
    }
    summary.files += 1;
    Ok(())
}

/// The names the selected items get at the top of the archive. Two selections can share a
/// name (`a/report.pdf` and `b/report.pdf`); an archive cannot hold the same name twice, so
/// the second becomes `report (2).pdf`. Compared without case, because the archive is
/// unpacked on file systems that ignore it.
#[derive(Default)]
struct RootNames(HashSet<String>);

impl RootNames {
    fn claim(&mut self, root: &Path, is_dir: bool) -> String {
        let name = root
            .file_name()
            .map(|s| entry_component(&s.to_string_lossy()))
            .unwrap_or_else(|| "item".to_string());
        if self.0.insert(name.to_lowercase()) {
            return name;
        }
        let (stem, extension) = match name.rfind('.') {
            Some(dot) if dot > 0 && !is_dir => name.split_at(dot),
            _ => (name.as_str(), ""),
        };
        let mut n = 2u32;
        loop {
            let candidate = format!("{stem} ({n}){extension}");
            if self.0.insert(candidate.to_lowercase()) {
                return candidate;
            }
            n += 1;
        }
    }
}

/// One component of an entry name. `\` is legal in a Unix file name but a separator to
/// every Windows unzip tool, which would unpack `a\b.txt` as a folder.
fn entry_component(name: &str) -> String {
    name.replace('\\', "_")
}

fn path_to_slash(path: &Path) -> String {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(entry_component(&s.to_string_lossy())),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Formats that are already compressed: deflating them again costs minutes on a folder of
/// videos and saves nothing.
fn compression_for(path: &Path) -> CompressionMethod {
    const COMPRESSED: &[&str] = &[
        "7z", "aac", "apk", "avi", "avif", "br", "bz2", "dmg", "docx", "epub", "flac", "gif", "gz",
        "heic", "heif", "jar", "jpeg", "jpg", "m4a", "m4v", "mkv", "mov", "mp3", "mp4", "mpg",
        "ogg", "opus", "pptx", "png", "rar", "tgz", "webm", "webp", "xlsx", "xz", "zip", "zst",
    ];
    let compressed = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| COMPRESSED.contains(&e.to_ascii_lowercase().as_str()));
    if compressed {
        CompressionMethod::Stored
    } else {
        CompressionMethod::Deflated
    }
}

#[cfg(unix)]
fn is_executable(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_meta: &std::fs::Metadata) -> bool {
    false
}

/// A file time as a ZIP timestamp: local time, as every unzip tool reads it. Times the
/// format cannot hold (before 1980) fall back to its default.
fn zip_time(modified: Option<SystemTime>) -> zip::DateTime {
    let Some(modified) = modified else {
        return zip::DateTime::default();
    };
    let local: DateTime<Local> = modified.into();
    u16::try_from(local.year())
        .ok()
        .and_then(|year| {
            zip::DateTime::from_date_and_time(
                year,
                local.month() as u8,
                local.day() as u8,
                local.hour() as u8,
                local.minute() as u8,
                local.second() as u8,
            )
            .ok()
        })
        .unwrap_or_default()
}

fn zip_write_error(err: zip::result::ZipError) -> StorageError {
    match err {
        zip::result::ZipError::Io(err) => StorageError::Io(err),
        other => StorageError::Zip(other.to_string()),
    }
}

/// Keep the I/O error inside a directory walk failure: "permission denied" and "not found"
/// are things the user can act on.
fn walk_error(err: walkdir::Error) -> StorageError {
    let text = err.to_string();
    match err.into_io_error() {
        Some(io) => StorageError::Io(io),
        None => StorageError::Zip(text),
    }
}

/// How much a received archive may unpack to. Nothing here depends on what the archive or
/// the link says about itself: bytes are counted as they are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExtractLimits {
    /// Most entries (files and folders) an archive may have.
    pub max_entries: usize,
    /// Most bytes an archive may unpack to, whatever its size.
    pub max_total_bytes: u64,
    /// Most times its own size an archive may unpack to ...
    pub max_ratio: u64,
    /// ... once it unpacks to more than this. Small archives of very compressible data
    /// (logs, empty database pages) are ordinary and stay below it.
    pub ratio_floor_bytes: u64,
    /// Free space to leave on the destination's file system.
    pub free_space_reserve: u64,
}

impl Default for ExtractLimits {
    fn default() -> Self {
        Self {
            max_entries: 250_000,
            max_total_bytes: u64::MAX,
            max_ratio: 200,
            ratio_floor_bytes: 1024 * 1024 * 1024,
            free_space_reserve: 512 * 1024 * 1024,
        }
    }
}

/// What stops an extraction, and why, once `allowed` bytes are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Budget {
    allowed: u64,
    /// Whether the limit is the space on the disk (as opposed to a safety limit).
    disk_bound: bool,
}

impl ExtractLimits {
    /// The most that may be written for an archive of `zip_bytes`, with `free_bytes`
    /// available where it is unpacked (`None` when the system would not say).
    fn budget(&self, zip_bytes: u64, free_bytes: Option<u64>) -> Budget {
        let by_ratio = zip_bytes
            .saturating_mul(self.max_ratio)
            .max(self.ratio_floor_bytes);
        let safety = by_ratio.min(self.max_total_bytes);
        match free_bytes.map(|free| free.saturating_sub(self.free_space_reserve)) {
            Some(space) if space < safety => Budget {
                allowed: space,
                disk_bound: true,
            },
            _ => Budget {
                allowed: safety,
                disk_bound: false,
            },
        }
    }
}

impl Budget {
    fn exceeded(&self) -> StorageError {
        if self.disk_bound {
            StorageError::Io(io::Error::new(
                io::ErrorKind::StorageFull,
                "not enough free disk space to unpack the archive",
            ))
        } else {
            StorageError::ArchiveRejected(
                "the archive unpacks to far more data than its size allows".into(),
            )
        }
    }
}

/// Extract a ZIP archive into `dest_dir` with the default [`ExtractLimits`].
pub fn extract_zip_safely(zip_path: &Path, dest_dir: &Path) -> Result<Vec<PathBuf>, StorageError> {
    extract_zip_with_limits(zip_path, dest_dir, &ExtractLimits::default())
}

/// Extract a ZIP archive that came from somewhere else into `dest_dir`.
///
/// - Entry names are untrusted: a name that would leave `dest_dir` rejects the whole archive,
///   and what remains is made safe for this platform.
/// - Nothing that already exists is replaced or merged into. The archive is unpacked into a
///   new, empty staging folder inside `dest_dir`, and its top-level items are then given
///   free names there (`photos (2)`).
/// - Links in the archive are not created.
/// - The amount unpacked is bounded by `limits` and by the free disk space, counted in bytes
///   actually written.
/// - On any failure everything unpacked so far is removed.
///
/// Returns the final paths of the extracted files, in archive order.
pub fn extract_zip_with_limits(
    zip_path: &Path,
    dest_dir: &Path,
    limits: &ExtractLimits,
) -> Result<Vec<PathBuf>, StorageError> {
    extract_zip_cancellable(zip_path, dest_dir, limits, &AtomicBool::new(false))
}

/// [`extract_zip_with_limits`] that stops, removing what it unpacked, once `cancel` is set.
pub fn extract_zip_cancellable(
    zip_path: &Path,
    dest_dir: &Path,
    limits: &ExtractLimits,
    cancel: &AtomicBool,
) -> Result<Vec<PathBuf>, StorageError> {
    std::fs::create_dir_all(dest_dir)?;
    let file = File::open(zip_path)?;
    let zip_bytes = file.metadata()?.len();
    let mut archive = ZipArchive::new(io::BufReader::new(file)).map_err(zip_read_error)?;
    if archive.len() > limits.max_entries {
        return Err(StorageError::ArchiveRejected(format!(
            "the archive has {} entries; at most {} are accepted",
            archive.len(),
            limits.max_entries
        )));
    }
    let budget = limits.budget(zip_bytes, fs4::available_space(dest_dir).ok());
    // What the archive says about itself is not trusted to be small, but when it already
    // admits to being too large there is no point in writing any of it.
    if archive
        .decompressed_size()
        .is_some_and(|declared| declared > u128::from(budget.allowed))
    {
        return Err(budget.exceeded());
    }

    let staging = Staging::create(dest_dir)?;
    let mut staged = Vec::new();
    let mut written: u64 = 0;
    let mut buffer = vec![0u8; COPY_BUFFER];
    // One for the whole archive: many entries of one name cost one look each, not a count
    // from `(2)` every time.
    let mut names = NamePicker::new();

    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(zip_read_error)?;
        if entry.is_symlink() {
            continue;
        }
        let rel = {
            let name = entry.name().map_err(zip_read_error)?;
            sanitize_relative_path(&name).map_err(|err| {
                StorageError::ArchiveRejected(format!(
                    "the archive has an unsafe entry path: {err}"
                ))
            })?
        };
        let out_path = staging.path.join(&rel);

        if entry.is_dir() {
            std::fs::create_dir_all(&out_path)?;
            continue;
        }
        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let (mut out_file, out_path) = create_new_file(&out_path, &mut names)?;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(StorageError::Io(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "unpacking was cancelled",
                )));
            }
            let n = entry.read(&mut buffer).map_err(entry_read_error)?;
            if n == 0 {
                break;
            }
            written += n as u64;
            if written > budget.allowed {
                return Err(budget.exceeded());
            }
            out_file.write_all(&buffer[..n])?;
        }
        out_file.flush()?;
        if let Some(modified) = entry.last_modified().and_then(system_time) {
            // Cosmetic: a file that cannot take a timestamp is still the right file.
            let _ = out_file.set_modified(modified);
        }
        staged.push(out_path);
    }

    staging.publish(dest_dir, staged)
}

/// Create `path`, which must not exist. Two entries can claim one name (a damaged or
/// hostile archive, or names that differ only in case on a file system that ignores it):
/// the later one gets the next free name instead of replacing the earlier one.
fn create_new_file(path: &Path, names: &mut NamePicker) -> io::Result<(File, PathBuf)> {
    let mut candidate = path.to_path_buf();
    let dir = path.parent().unwrap_or(Path::new(""));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    for _ in 0..1000 {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((file, candidate)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                candidate = names.file(dir, &name);
            }
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no free file name found",
    ))
}

/// The folder an archive is unpacked into before any of it gets a final name. It is new and
/// empty, so no entry can meet an existing file or link. Dropped without [`publish`], it is
/// removed with everything in it.
///
/// [`publish`]: Staging::publish
struct Staging {
    path: PathBuf,
}

impl Staging {
    fn create(dest_dir: &Path) -> io::Result<Self> {
        loop {
            let path = temp_sibling(&dest_dir.join("archive"));
            match std::fs::create_dir(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            }
        }
    }

    /// Move the top-level items into `dest_dir` under free names and return where each staged
    /// file ended up. If an item cannot be placed, the ones already placed are removed again:
    /// half an archive must not look like a finished download.
    fn publish(self, dest_dir: &Path, staged: Vec<PathBuf>) -> Result<Vec<PathBuf>, StorageError> {
        let mut tops: Vec<_> = std::fs::read_dir(&self.path)?.collect::<Result<_, _>>()?;
        tops.sort_by_key(|entry| entry.file_name());

        let mut placed: Vec<(PathBuf, PathBuf)> = Vec::new();
        for top in tops {
            let name = top.file_name().to_string_lossy().into_owned();
            let from = top.path();
            let result = top.file_type().and_then(|file_type| {
                if file_type.is_dir() {
                    place_dir(&from, dest_dir, &name)
                } else {
                    place_file(&from, dest_dir, &name)
                }
            });
            match result {
                Ok(to) => placed.push((from, to)),
                Err(err) => {
                    for (_, done) in &placed {
                        remove_any(done);
                    }
                    return Err(err.into());
                }
            }
        }

        Ok(staged
            .into_iter()
            .filter_map(|path| {
                placed.iter().find_map(|(from, to)| {
                    let rest = path.strip_prefix(from).ok()?;
                    Some(if rest.as_os_str().is_empty() {
                        to.clone()
                    } else {
                        to.join(rest)
                    })
                })
            })
            .collect())
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn remove_any(path: &Path) {
    let _ = match path.symlink_metadata() {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(_) => Ok(()),
    };
}

/// A ZIP timestamp (local time, as written by [`zip_time`] and every other zip tool).
fn system_time(time: zip::DateTime) -> Option<SystemTime> {
    let naive = chrono::NaiveDate::from_ymd_opt(
        i32::from(time.year()),
        u32::from(time.month()),
        u32::from(time.day()),
    )?
    .and_hms_opt(
        u32::from(time.hour()),
        u32::from(time.minute()),
        u32::from(time.second()),
    )?;
    Some(naive.and_local_timezone(Local).earliest()?.into())
}

/// An archive that cannot be read is the sender's doing, not an internal error.
fn zip_read_error(err: zip::result::ZipError) -> StorageError {
    match err {
        zip::result::ZipError::Io(err) => StorageError::Io(err),
        other => StorageError::ArchiveRejected(format!("the archive cannot be read: {other}")),
    }
}

/// Reading an entry reports damaged data (a bad checksum, a broken deflate stream) as an
/// I/O error of a kind no real device error has.
fn entry_read_error(err: io::Error) -> StorageError {
    match err.kind() {
        io::ErrorKind::InvalidData | io::ErrorKind::InvalidInput | io::ErrorKind::Other => {
            StorageError::ArchiveRejected(format!("the archive is damaged: {err}"))
        }
        _ => StorageError::Io(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::safe_path::sanitize_file_name;
    use tempfile::tempdir;

    fn tree(dir: &Path) -> Vec<String> {
        if !dir.exists() {
            return Vec::new();
        }
        let mut names: Vec<_> = WalkDir::new(dir)
            .min_depth(1)
            .into_iter()
            .map(|e| {
                let e = e.unwrap();
                path_to_slash(e.path().strip_prefix(dir).unwrap())
            })
            .collect();
        names.sort();
        names
    }

    /// A zip written entry by entry, for archives the packer would never produce.
    fn raw_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let mut writer = ZipWriter::new(File::create(path).unwrap());
        for (name, data) in entries {
            if name.ends_with('/') {
                writer
                    .add_directory(*name, SimpleFileOptions::default())
                    .unwrap();
            } else {
                writer
                    .start_file(*name, SimpleFileOptions::default())
                    .unwrap();
                writer.write_all(data).unwrap();
            }
        }
        writer.finish().unwrap();
    }

    #[test]
    fn pack_and_extract_nested_directory() {
        let src = tempdir().unwrap();
        let nested = src.path().join("my_folder").join("sub");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(src.path().join("my_folder").join("a.txt"), b"alpha").unwrap();
        std::fs::write(nested.join("b.txt"), b"beta").unwrap();
        std::fs::create_dir(src.path().join("my_folder").join("empty")).unwrap();

        let out = tempdir().unwrap();
        let zip_file = out.path().join("bundle.zip");
        let summary = pack_paths_to_zip_with(
            &[src.path().join("my_folder")],
            &zip_file,
            PackControl::default(),
        )
        .unwrap();
        assert_eq!(summary, PackSummary { bytes: 9, files: 2 });

        let extract_dir = out.path().join("extracted");
        let files = extract_zip_safely(&zip_file, &extract_dir).unwrap();
        assert_eq!(
            files,
            [
                extract_dir.join("my_folder/a.txt"),
                extract_dir.join("my_folder/sub/b.txt")
            ]
        );
        assert_eq!(std::fs::read(&files[0]).unwrap(), b"alpha");
        assert_eq!(std::fs::read(&files[1]).unwrap(), b"beta");
        // Empty folders arrive too, and the staging folder is gone.
        assert_eq!(
            tree(&extract_dir),
            [
                "my_folder",
                "my_folder/a.txt",
                "my_folder/empty",
                "my_folder/sub",
                "my_folder/sub/b.txt"
            ]
        );
    }

    /// `a/report.pdf` and `b/report.pdf` used to fail with "Duplicate filename", and two
    /// folders of one name would have been merged.
    #[test]
    fn selections_with_the_same_name_are_all_packed() {
        let src = tempdir().unwrap();
        for (dir, content) in [("a", "from a"), ("b", "from b"), ("c", "from c")] {
            std::fs::create_dir_all(src.path().join(dir).join("album")).unwrap();
            std::fs::write(src.path().join(dir).join("report.pdf"), content).unwrap();
            std::fs::write(src.path().join(dir).join("album/x.jpg"), content).unwrap();
        }
        // Differs only in case: still one name once unpacked on Windows or macOS.
        std::fs::write(src.path().join("c/REPORT.PDF"), "from c, shouting").unwrap();
        let selection = [
            src.path().join("a/report.pdf"),
            src.path().join("b/report.pdf"),
            src.path().join("c/REPORT.PDF"),
            src.path().join("a/album"),
            src.path().join("b/album"),
        ];

        let out = tempdir().unwrap();
        let zip_file = out.path().join("bundle.zip");
        let summary =
            pack_paths_to_zip_with(&selection, &zip_file, PackControl::default()).unwrap();
        assert_eq!(summary.files, 5);

        let dest = out.path().join("x");
        extract_zip_safely(&zip_file, &dest).unwrap();
        let read = |name: &str| std::fs::read_to_string(dest.join(name)).unwrap();
        assert_eq!(read("report.pdf"), "from a");
        assert_eq!(read("report (2).pdf"), "from b");
        assert_eq!(read("REPORT (3).PDF"), "from c, shouting");
        assert_eq!(read("album/x.jpg"), "from a");
        assert_eq!(read("album (2)/x.jpg"), "from b");
    }

    /// Standard unzip tools restore the stored mode. Folders stored as 0644 could not be
    /// entered, scripts lost their execute bit and everything was dated 1980.
    #[cfg(unix)]
    #[test]
    fn entries_carry_usable_modes_and_real_timestamps() {
        use std::os::unix::fs::PermissionsExt;
        let src = tempdir().unwrap();
        let folder = src.path().join("tool");
        std::fs::create_dir_all(folder.join("bin")).unwrap();
        std::fs::write(folder.join("bin/run.sh"), b"#!/bin/sh\n").unwrap();
        std::fs::write(folder.join("readme.txt"), b"hi").unwrap();
        std::fs::set_permissions(
            folder.join("bin/run.sh"),
            std::fs::Permissions::from_mode(0o750),
        )
        .unwrap();
        let stamp = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        File::options()
            .write(true)
            .open(folder.join("readme.txt"))
            .unwrap()
            .set_modified(stamp)
            .unwrap();

        let out = tempdir().unwrap();
        let zip_file = out.path().join("tool.zip");
        pack_paths_to_zip(&[folder], &zip_file).unwrap();

        let mut archive = ZipArchive::new(File::open(&zip_file).unwrap()).unwrap();
        let mode = |archive: &mut ZipArchive<File>, name: &str| {
            archive.by_name(name).unwrap().unix_mode().unwrap() & 0o7777
        };
        assert_eq!(mode(&mut archive, "tool/"), 0o755);
        assert_eq!(mode(&mut archive, "tool/bin/"), 0o755);
        assert_eq!(mode(&mut archive, "tool/bin/run.sh"), 0o755);
        assert_eq!(mode(&mut archive, "tool/readme.txt"), 0o644);

        let stored = archive
            .by_name("tool/readme.txt")
            .unwrap()
            .last_modified()
            .unwrap();
        // ZIP times have two-second resolution.
        let off_by = |time: SystemTime| {
            time.duration_since(stamp)
                .unwrap_or_else(|e| e.duration())
                .as_secs()
        };
        assert!(off_by(system_time(stored).unwrap()) <= 2, "stored {stored}");

        // And unpacking gives the file its time back.
        let dest = out.path().join("x");
        let files = extract_zip_safely(&zip_file, &dest).unwrap();
        let readme = files.iter().find(|p| p.ends_with("readme.txt")).unwrap();
        assert!(off_by(std::fs::metadata(readme).unwrap().modified().unwrap()) <= 2);
    }

    #[test]
    fn a_failed_or_cancelled_pack_leaves_no_archive_behind() {
        let src = tempdir().unwrap();
        std::fs::write(src.path().join("a.txt"), vec![7u8; 1024]).unwrap();
        let out = tempdir().unwrap();

        // A selection that does not exist fails after the archive file was created.
        let zip_file = out.path().join("missing.zip");
        let err = pack_paths_to_zip(
            &[src.path().join("a.txt"), src.path().join("gone.txt")],
            &zip_file,
        )
        .unwrap_err();
        assert!(matches!(err, StorageError::Io(ref e) if e.kind() == io::ErrorKind::NotFound));
        assert!(!zip_file.exists());

        let zip_file = out.path().join("cancelled.zip");
        let cancel = AtomicBool::new(true);
        let err = pack_paths_to_zip_with(
            &[src.path().join("a.txt")],
            &zip_file,
            PackControl {
                cancel: Some(&cancel),
                progress: None,
            },
        )
        .unwrap_err();
        assert!(matches!(err, StorageError::Io(ref e) if e.kind() == io::ErrorKind::Interrupted));
        assert!(!zip_file.exists());
        assert!(tree(out.path()).is_empty());
    }

    #[test]
    fn packing_reports_progress_in_source_bytes() {
        let src = tempdir().unwrap();
        std::fs::write(src.path().join("a.bin"), vec![1u8; 300_000]).unwrap();
        std::fs::write(src.path().join("b.bin"), vec![2u8; 500_000]).unwrap();
        let out = tempdir().unwrap();
        let seen = std::sync::Mutex::new(Vec::new());
        let progress = |bytes: u64| seen.lock().unwrap().push(bytes);
        pack_paths_to_zip_with(
            &[src.path().join("a.bin"), src.path().join("b.bin")],
            &out.path().join("p.zip"),
            PackControl {
                cancel: None,
                progress: Some(&progress),
            },
        )
        .unwrap();
        let seen = seen.into_inner().unwrap();
        assert!(seen.windows(2).all(|w| w[0] < w[1]), "{seen:?}");
        assert_eq!(seen.last(), Some(&800_000));
    }

    #[test]
    fn media_is_stored_and_everything_else_deflated() {
        assert_eq!(
            compression_for(Path::new("/x/Holiday.MP4")),
            CompressionMethod::Stored
        );
        assert_eq!(
            compression_for(Path::new("a.tar.gz")),
            CompressionMethod::Stored
        );
        assert_eq!(
            compression_for(Path::new("notes.txt")),
            CompressionMethod::Deflated
        );
        assert_eq!(
            compression_for(Path::new("Makefile")),
            CompressionMethod::Deflated
        );
    }

    #[test]
    fn entries_that_try_to_leave_the_destination_reject_the_archive() {
        let work = tempdir().unwrap();
        for hostile in [
            "../escaped.txt",
            "docs/../../escaped.txt",
            "/abs/escaped.txt",
        ] {
            let zip_file = work.path().join("hostile.zip");
            raw_zip(
                &zip_file,
                &[("ok.txt", b"fine"), (hostile, b"should never land")],
            );
            let dest = work.path().join("dest");
            let err = extract_zip_safely(&zip_file, &dest).unwrap_err();
            assert!(
                matches!(err, StorageError::ArchiveRejected(_)),
                "{hostile}: {err}"
            );
            // Nothing was kept, not even the harmless entry before it, and nothing escaped.
            assert!(tree(&dest).is_empty(), "{hostile}: {:?}", tree(&dest));
            assert!(!work.path().join("escaped.txt").exists(), "{hostile}");
        }
        // Zip names are `/`-separated. A backslash or a drive letter is part of a name:
        // harmless where the platform allows it, replaced where it does not (`safe_path`),
        // and inside the destination either way.
        for odd in ["C:\\Windows\\escaped.txt", "..\\escaped.txt"] {
            let zip_file = work.path().join("odd.zip");
            raw_zip(&zip_file, &[(odd, b"stays inside")]);
            let dest = work.path().join(format!("dest-{}", odd.len()));
            let files = extract_zip_safely(&zip_file, &dest).unwrap();
            assert_eq!(files.len(), 1, "{odd}");
            assert_eq!(files[0].parent(), Some(dest.as_path()), "{odd}");
            assert!(!work.path().join("escaped.txt").exists(), "{odd}");
        }
    }

    #[test]
    fn extraction_never_replaces_or_merges_into_what_is_already_there() {
        let work = tempdir().unwrap();
        let dest = work.path().join("dest");
        std::fs::create_dir_all(dest.join("album")).unwrap();
        std::fs::write(dest.join("album/cover.jpg"), b"my cover").unwrap();
        std::fs::write(dest.join("notes.txt"), b"my notes").unwrap();

        let zip_file = work.path().join("in.zip");
        raw_zip(
            &zip_file,
            &[
                ("notes.txt", b"their notes"),
                ("album/", b""),
                ("album/cover.jpg", b"their cover"),
                // Windows-only trouble, defused on every platform.
                ("aux.txt", b"device"),
                ("stream.txt:hidden", b"ads"),
            ],
        );
        let files = extract_zip_safely(&zip_file, &dest).unwrap();

        assert_eq!(std::fs::read(dest.join("notes.txt")).unwrap(), b"my notes");
        assert_eq!(
            std::fs::read(dest.join("album/cover.jpg")).unwrap(),
            b"my cover"
        );
        // `aux.txt` and `stream.txt:hidden` are trouble on Windows only; what they become is
        // `safe_path`'s rule for this platform.
        let device = sanitize_file_name("aux.txt");
        let stream = sanitize_file_name("stream.txt:hidden");
        let mut expected = vec![
            device.clone(),
            "album".to_owned(),
            "album (2)".to_owned(),
            "album (2)/cover.jpg".to_owned(),
            "album/cover.jpg".to_owned(),
            "notes (2).txt".to_owned(),
            "notes.txt".to_owned(),
            stream.clone(),
        ];
        expected.sort();
        assert_eq!(tree(&dest), expected);
        assert_eq!(
            files,
            [
                dest.join("notes (2).txt"),
                dest.join("album (2)/cover.jpg"),
                dest.join(device),
                dest.join(stream),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_the_destination_is_not_written_through() {
        let work = tempdir().unwrap();
        let outside = work.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        let dest = work.path().join("dest");
        std::fs::create_dir(&dest).unwrap();
        // `dest/album` leads out of the destination.
        std::os::unix::fs::symlink(&outside, dest.join("album")).unwrap();

        let zip_file = work.path().join("in.zip");
        raw_zip(&zip_file, &[("album/planted.txt", b"x")]);
        let files = extract_zip_safely(&zip_file, &dest).unwrap();

        assert_eq!(files, [dest.join("album (2)/planted.txt")]);
        assert!(tree(&outside).is_empty());
    }

    #[test]
    fn two_entries_with_one_name_both_survive() {
        let work = tempdir().unwrap();
        let zip_file = work.path().join("in.zip");
        // The zip crate refuses to write one name twice; two names that are the same once
        // sanitised reach the same code.
        raw_zip(&zip_file, &[("a?.txt", b"first"), ("a*.txt", b"second")]);
        let dest = work.path().join("dest");
        let files = extract_zip_safely(&zip_file, &dest).unwrap();
        // Where `?` and `*` are allowed the names are already apart; where they are not, the
        // second one is numbered.
        assert_eq!(files.len(), 2);
        assert_ne!(files[0], files[1]);
        assert!(files.iter().all(|f| f.parent() == Some(dest.as_path())));
        assert_eq!(std::fs::read(&files[0]).unwrap(), b"first");
        assert_eq!(std::fs::read(&files[1]).unwrap(), b"second");
    }

    /// Many entries that end up with one name all survive, each under its own number, and
    /// the names are handed out in order (one look each, not a count from `(2)` per entry).
    #[test]
    fn many_entries_with_one_name_are_numbered_in_order() {
        let work = tempdir().unwrap();
        let zip_file = work.path().join("in.zip");
        // Control characters become `_`: thirty names that are all `a_.txt` once sanitised.
        let names: Vec<String> = (1u8..=30).map(|c| format!("a{}.txt", c as char)).collect();
        let bodies: Vec<Vec<u8>> = (1u8..=30).map(|c| vec![c; 3]).collect();
        let entries: Vec<(&str, &[u8])> = names
            .iter()
            .zip(&bodies)
            .map(|(n, b)| (n.as_str(), b.as_slice()))
            .collect();
        raw_zip(&zip_file, &entries);
        let dest = work.path().join("dest");
        let files = extract_zip_safely(&zip_file, &dest).unwrap();
        assert_eq!(files.len(), 30);
        let mut seen = std::collections::HashSet::new();
        for (i, file) in files.iter().enumerate() {
            assert!(seen.insert(file.clone()), "{} twice", file.display());
            assert_eq!(std::fs::read(file).unwrap(), bodies[i]);
        }
        assert!(dest.join("a_.txt").exists());
        assert!(dest.join("a_ (30).txt").exists());
    }

    /// Under half a megabyte that unpacks to a quarter of a gigabyte: extraction used to
    /// write all of it.
    #[test]
    fn a_zip_bomb_is_stopped_by_the_bytes_written_and_leaves_nothing() {
        let work = tempdir().unwrap();
        let zip_file = work.path().join("bomb.zip");
        let mut writer = ZipWriter::new(File::create(&zip_file).unwrap());
        let zeros = vec![0u8; 1024 * 1024];
        for i in 0..4 {
            writer
                .start_file(format!("layer{i}.bin"), SimpleFileOptions::default())
                .unwrap();
            for _ in 0..64 {
                writer.write_all(&zeros).unwrap();
            }
        }
        writer.finish().unwrap();
        let zip_bytes = std::fs::metadata(&zip_file).unwrap().len();
        assert!(zip_bytes < 512 * 1024, "{zip_bytes}");

        let limits = ExtractLimits {
            max_ratio: 100,
            ratio_floor_bytes: 16 * 1024 * 1024,
            free_space_reserve: 0,
            ..ExtractLimits::default()
        };
        let dest = work.path().join("dest");
        let err = extract_zip_with_limits(&zip_file, &dest, &limits).unwrap_err();
        assert!(matches!(err, StorageError::ArchiveRejected(_)), "{err}");
        assert!(tree(&dest).is_empty(), "{:?}", tree(&dest));
    }

    /// The sizes an archive declares are whatever its author wrote. An entry that claims
    /// to be tiny is still counted byte by byte.
    #[test]
    fn declared_sizes_are_not_trusted() {
        let work = tempdir().unwrap();
        let zip_file = work.path().join("liar.zip");
        raw_zip(&zip_file, &[("big.bin", &vec![0u8; 4 * 1024 * 1024])]);

        // Rewrite the uncompressed size in the central directory (offset 24 of its entry)
        // and in the local header (offset 22) to 1 byte. The data still inflates to 4 MiB.
        let mut bytes = std::fs::read(&zip_file).unwrap();
        let central = bytes
            .windows(4)
            .rposition(|w| w == b"PK\x01\x02")
            .expect("central directory entry");
        bytes[central + 24..central + 28].copy_from_slice(&1u32.to_le_bytes());
        assert_eq!(&bytes[..4], b"PK\x03\x04");
        bytes[22..26].copy_from_slice(&1u32.to_le_bytes());
        std::fs::write(&zip_file, &bytes).unwrap();

        let limits = ExtractLimits {
            max_total_bytes: 1024 * 1024,
            free_space_reserve: 0,
            ..ExtractLimits::default()
        };
        let dest = work.path().join("dest");
        let err = extract_zip_with_limits(&zip_file, &dest, &limits).unwrap_err();
        assert!(matches!(err, StorageError::ArchiveRejected(_)), "{err}");
        assert!(tree(&dest).is_empty());
    }

    #[test]
    fn a_cancelled_extraction_leaves_nothing() {
        let work = tempdir().unwrap();
        let zip_file = work.path().join("in.zip");
        raw_zip(&zip_file, &[("a.txt", b"one"), ("b/c.txt", b"two")]);
        let dest = work.path().join("dest");
        let err = extract_zip_cancellable(
            &zip_file,
            &dest,
            &ExtractLimits::default(),
            &AtomicBool::new(true),
        )
        .unwrap_err();
        assert!(matches!(err, StorageError::Io(ref e) if e.kind() == io::ErrorKind::Interrupted));
        assert!(tree(&dest).is_empty());
    }

    #[test]
    fn too_many_entries_are_refused_before_anything_is_written() {
        let work = tempdir().unwrap();
        let zip_file = work.path().join("many.zip");
        let names: Vec<String> = (0..20).map(|i| format!("f{i}.txt")).collect();
        let entries: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b"x"[..])).collect();
        raw_zip(&zip_file, &entries);
        let limits = ExtractLimits {
            max_entries: 10,
            ..ExtractLimits::default()
        };
        let dest = work.path().join("dest");
        let err = extract_zip_with_limits(&zip_file, &dest, &limits).unwrap_err();
        assert!(matches!(err, StorageError::ArchiveRejected(_)), "{err}");
        assert!(tree(&dest).is_empty());
    }

    #[test]
    fn the_budget_is_the_tightest_of_ratio_ceiling_and_free_space() {
        let limits = ExtractLimits {
            max_entries: 10,
            max_total_bytes: 10_000,
            max_ratio: 100,
            ratio_floor_bytes: 1_000,
            free_space_reserve: 500,
        };
        let allowed = |zip, free| limits.budget(zip, free);
        // Small archives may always reach the floor.
        assert_eq!(allowed(1, None).allowed, 1_000);
        // Larger ones their ratio ...
        assert_eq!(allowed(50, None).allowed, 5_000);
        // ... up to the ceiling.
        assert_eq!(allowed(5_000, None).allowed, 10_000);
        assert!(!allowed(5_000, None).disk_bound);
        // Free space, less the reserve, wins when it is tighter, and is reported as such.
        let tight = allowed(50, Some(2_500));
        assert_eq!((tight.allowed, tight.disk_bound), (2_000, true));
        assert!(matches!(
            tight.exceeded(),
            StorageError::Io(ref e) if e.kind() == io::ErrorKind::StorageFull
        ));
        assert_eq!(allowed(50, Some(100)).allowed, 0);
        assert!(!allowed(50, Some(1_000_000)).disk_bound);
    }

    #[test]
    fn links_in_an_archive_are_not_created() {
        let work = tempdir().unwrap();
        let zip_file = work.path().join("links.zip");
        let mut writer = ZipWriter::new(File::create(&zip_file).unwrap());
        writer
            .add_symlink("escape", "/etc", SimpleFileOptions::default())
            .unwrap();
        writer
            .start_file("real.txt", SimpleFileOptions::default())
            .unwrap();
        writer.write_all(b"real").unwrap();
        writer.finish().unwrap();

        let dest = work.path().join("dest");
        let files = extract_zip_safely(&zip_file, &dest).unwrap();
        assert_eq!(files, [dest.join("real.txt")]);
        assert_eq!(tree(&dest), ["real.txt"]);
    }

    #[test]
    fn a_file_that_is_not_an_archive_is_rejected_not_an_internal_error() {
        let work = tempdir().unwrap();
        let not_zip = work.path().join("x.zip");
        std::fs::write(&not_zip, b"this is not a zip archive at all").unwrap();
        let err = extract_zip_safely(&not_zip, &work.path().join("dest")).unwrap_err();
        assert!(matches!(err, StorageError::ArchiveRejected(_)), "{err}");
    }

    /// Writes runs of zeros as holes, so that a test can move gigabytes through the packer
    /// without the disk (or a RAM-backed temp dir) having to hold them.
    struct SparseSink {
        file: File,
        len: u64,
    }

    impl Write for SparseSink {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            // Compared a block at a time: a byte loop is too slow in an unoptimised build.
            const ZEROS: [u8; 4096] = [0; 4096];
            if buf.chunks(ZEROS.len()).all(|c| c == &ZEROS[..c.len()]) {
                self.file.seek(io::SeekFrom::Current(buf.len() as i64))?;
            } else {
                self.file.write_all(buf)?;
            }
            self.len = self.len.max(self.file.stream_position()?);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            // A hole at the very end only exists once the file is that long.
            self.file.set_len(self.len)
        }
    }

    impl Seek for SparseSink {
        fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
            self.file.seek(pos)
        }
    }

    /// A member over 4 GiB needs ZIP64 sizes; without them packing failed after minutes
    /// with "Large file option has not been set".
    ///
    /// Source and archive are both sparse files of zeros (`.mkv` is stored, not deflated),
    /// so the 4 GiB go through the packer but never reach a disk.
    #[test]
    #[cfg_attr(
        windows,
        ignore = "NTFS files are not sparse by default: this would write 8 GiB"
    )]
    fn a_member_over_four_gib_is_packed_with_zip64_sizes() {
        const SIZE: u64 = 4 * 1024 * 1024 * 1024 + 4096;
        let work = tempdir().unwrap();
        let folder = work.path().join("videos");
        std::fs::create_dir(&folder).unwrap();
        File::create(folder.join("holiday.mkv"))
            .unwrap()
            .set_len(SIZE)
            .unwrap();
        std::fs::write(folder.join("small.txt"), b"next to it").unwrap();

        let zip_file = work.path().join("videos.zip");
        let sink = SparseSink {
            file: File::create(&zip_file).unwrap(),
            len: 0,
        };
        let summary = pack_into(sink, &[folder], PackControl::default()).unwrap();
        assert_eq!(summary.bytes, SIZE + 10);
        assert_eq!(summary.files, 2);

        let mut archive = ZipArchive::new(File::open(&zip_file).unwrap()).unwrap();
        let big = archive.by_name("videos/holiday.mkv").unwrap();
        assert_eq!(big.size(), SIZE);
        assert_eq!(big.compressed_size(), SIZE);
        drop(big);
        // The member after the large one sits beyond 4 GiB: finding and reading it proves
        // the 64-bit offsets as well.
        let mut small = String::new();
        archive
            .by_name("videos/small.txt")
            .unwrap()
            .read_to_string(&mut small)
            .unwrap();
        assert_eq!(small, "next to it");
    }
}
