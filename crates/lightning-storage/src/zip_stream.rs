use crate::StorageError;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use walkdir::WalkDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

/// Pack one or more files/directories into a ZIP archive at `dest_zip`, preserving folder trees.
pub fn pack_paths_to_zip(paths: &[PathBuf], dest_zip: &Path) -> Result<u64, StorageError> {
    if let Some(parent) = dest_zip.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = File::create(dest_zip)?;
    let mut writer = ZipWriter::new(file);
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .unix_permissions(0o644);

    let mut total_bytes: u64 = 0;

    for root in paths {
        let meta = std::fs::metadata(root)?;
        let root_name = root
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "item".to_string());

        if meta.is_file() {
            writer
                .start_file(&root_name, options)
                .map_err(|e| StorageError::Zip(e.to_string()))?;
            let mut f = File::open(root)?;
            total_bytes += io::copy(&mut f, &mut writer)?;
        } else if meta.is_dir() {
            for entry in WalkDir::new(root) {
                let entry = entry.map_err(|e| StorageError::Zip(e.to_string()))?;
                let path = entry.path();
                let rel = path
                    .strip_prefix(root)
                    .map_err(|e| StorageError::Zip(e.to_string()))?;

                if rel.as_os_str().is_empty() {
                    continue;
                }

                let rel_slash = path_to_slash(rel);
                let zip_entry_name = format!("{root_name}/{rel_slash}");

                if entry.file_type().is_dir() {
                    writer
                        .add_directory(format!("{zip_entry_name}/"), options)
                        .map_err(|e| StorageError::Zip(e.to_string()))?;
                } else if entry.file_type().is_file() {
                    writer
                        .start_file(&zip_entry_name, options)
                        .map_err(|e| StorageError::Zip(e.to_string()))?;
                    let mut f = File::open(path)?;
                    total_bytes += io::copy(&mut f, &mut writer)?;
                }
            }
        }
    }

    let mut finished = writer
        .finish()
        .map_err(|e| StorageError::Zip(e.to_string()))?;
    finished.flush()?;
    Ok(total_bytes)
}

/// Extract a ZIP archive safely into `dest_dir`, rejecting path traversal ("Zip Slip") entries.
pub fn extract_zip_safely(zip_path: &Path, dest_dir: &Path) -> Result<Vec<PathBuf>, StorageError> {
    std::fs::create_dir_all(dest_dir)?;
    let file = File::open(zip_path)?;
    let mut archive = ZipArchive::new(file).map_err(|e| StorageError::Zip(e.to_string()))?;
    let mut extracted = Vec::new();

    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| StorageError::Zip(e.to_string()))?;
        let rel_path = sanitize_rel_path(entry.name())?;
        let out_path = dest_dir.join(&rel_path);

        if entry.is_dir() {
            std::fs::create_dir_all(&out_path)?;
        } else {
            if let Some(parent) = out_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut out_file = File::create(&out_path)?;
            let mut buf = [0u8; 64 * 1024];
            loop {
                let n = entry.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                out_file.write_all(&buf[..n])?;
            }
            extracted.push(out_path);
        }
    }
    Ok(extracted)
}

fn path_to_slash(path: &Path) -> String {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().to_string()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn sanitize_rel_path(name: &str) -> Result<PathBuf, StorageError> {
    let mut clean = PathBuf::new();
    for comp in Path::new(name).components() {
        match comp {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(StorageError::Zip(format!("unsafe zip entry path: {name}")));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(StorageError::Zip("empty zip entry path".into()));
    }
    Ok(clean)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn pack_and_extract_nested_directory() {
        let src = tempdir().unwrap();
        let nested = src.path().join("my_folder").join("sub");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(src.path().join("my_folder").join("a.txt"), b"alpha").unwrap();
        std::fs::write(nested.join("b.txt"), b"beta").unwrap();

        let out = tempdir().unwrap();
        let zip_file = out.path().join("bundle.zip");
        pack_paths_to_zip(&[src.path().join("my_folder")], &zip_file).unwrap();

        let extract_dir = out.path().join("extracted");
        let files = extract_zip_safely(&zip_file, &extract_dir).unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(
            std::fs::read(extract_dir.join("my_folder/a.txt")).unwrap(),
            b"alpha"
        );
        assert_eq!(
            std::fs::read(extract_dir.join("my_folder/sub/b.txt")).unwrap(),
            b"beta"
        );
    }
}
