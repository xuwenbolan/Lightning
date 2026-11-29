//! What a collection cannot say about a folder: which of its folders are empty and which of
//! its files are executable.
//!
//! An `iroh-blobs` collection is a list of file names with their content, nothing more. A
//! folder with no file in it does not appear, and neither does a permission bit. When a
//! share has either, the sender adds one more entry, named [`MANIFEST_NAME`] and placed
//! last, whose content is this manifest as JSON. A receiver that knows it applies it and
//! does not save it; an older one (0.1.0) saves it as a small hidden file next to the
//! download and is otherwise unaffected. A share that needs no manifest has none, so most
//! shares look exactly as they did.
//!
//! Not carried, on purpose: modification times (a received file is dated when it arrived,
//! like any download) and symbolic links (recreating a link from the other side's word is a
//! way out of the download folder; see `seed.rs` for what happens to links instead).

use serde::{Deserialize, Serialize};

/// The collection entry that holds the manifest.
pub(crate) const MANIFEST_NAME: &str = ".lightning-manifest.json";

/// Larger than any real manifest; what is bigger is not read into memory.
pub(crate) const MAX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;

const MANIFEST_VERSION: u32 = 1;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ShareManifest {
    /// Marks the entry as a manifest and not a file that happens to have its name.
    lightning_manifest: u32,
    /// Folders with nothing in them, by their path in the collection (`photos/2024/empty`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) empty_dirs: Vec<String>,
    /// Files that are executable on the sender, by their name in the collection.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) executable: Vec<String>,
}

impl ShareManifest {
    pub(crate) fn new(empty_dirs: Vec<String>, executable: Vec<String>) -> Self {
        Self {
            lightning_manifest: MANIFEST_VERSION,
            empty_dirs,
            executable,
        }
    }

    /// Nothing to say: the share goes out without a manifest.
    pub(crate) fn is_empty(&self) -> bool {
        self.empty_dirs.is_empty() && self.executable.is_empty()
    }

    pub(crate) fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("a manifest is plain strings")
    }

    /// The manifest in `bytes`, or `None` when this is some other file: not JSON, not marked
    /// as a manifest, or marked with a version this build does not know (a newer manifest may
    /// mean things by its fields that this one would get wrong).
    pub(crate) fn decode(bytes: &[u8]) -> Option<Self> {
        let manifest: Self = serde_json::from_slice(bytes).ok()?;
        (manifest.lightning_manifest == MANIFEST_VERSION).then_some(manifest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_manifest_round_trips_and_leaves_out_what_is_empty() {
        let manifest = ShareManifest::new(vec!["proj/tmp".into()], vec![]);
        let json = String::from_utf8(manifest.encode()).unwrap();
        assert_eq!(
            json,
            r#"{"lightning_manifest":1,"empty_dirs":["proj/tmp"]}"#
        );
        assert_eq!(ShareManifest::decode(json.as_bytes()), Some(manifest));
        assert!(ShareManifest::new(vec![], vec![]).is_empty());
    }

    #[test]
    fn other_files_with_the_manifest_name_are_not_manifests() {
        for other in [
            &b""[..],
            b"not json",
            b"{}",
            br#"{"empty_dirs":["x"]}"#,
            br#"{"lightning_manifest":2,"empty_dirs":["x"]}"#,
            br#"["lightning_manifest"]"#,
        ] {
            assert_eq!(ShareManifest::decode(other), None);
        }
        // Fields a later build adds are ignored, not a reason to drop the rest.
        let newer = br#"{"lightning_manifest":1,"executable":["run.sh"],"future":true}"#;
        assert_eq!(ShareManifest::decode(newer).unwrap().executable, ["run.sh"]);
    }
}
