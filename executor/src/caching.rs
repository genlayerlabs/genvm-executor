use anyhow::{Context, Result};
use std::path::PathBuf;

/// tries to get cache directory
pub fn get_cache_dir(base_path: &str) -> Result<PathBuf> {
    let base_path = std::path::Path::new(base_path);

    std::fs::create_dir_all(base_path)
        .with_context(|| format!("creating cache directory at {}", base_path.display()))?;

    let test_path = base_path.join(".test");
    std::fs::write(&test_path, "").with_context(|| {
        format!(
            "writing test file to verify cache dir at {}",
            test_path.display()
        )
    })?;
    Ok(base_path.to_owned())
}

pub const PRECOMPILE_DIR_NAME: &str = "pc";

pub const DET_NON_DET_PRECOMPILED_SUFFIX: crate::rt::DetNondet<&str> = crate::rt::DetNondet {
    det: "det",
    non_det: "non-det",
};

pub const WINCH_PRECOMPILED_SUFFIX: crate::rt::DetNondet<&str> = crate::rt::DetNondet {
    det: "winch-det",
    non_det: "winch-non-det",
};

/// The extension of a precompiled module, which sits next to the other
/// backend's and mode's artifacts of the same file
pub fn precompiled_suffix(backend: crate::rt::supervisor::Backend, is_det: bool) -> &'static str {
    match backend {
        crate::rt::supervisor::Backend::Cranelift => DET_NON_DET_PRECOMPILED_SUFFIX.get(is_det),
        crate::rt::supervisor::Backend::Winch => WINCH_PRECOMPILED_SUFFIX.get(is_det),
    }
}

pub fn path_in_zip_to_hash(path: &str) -> String {
    use sha3::digest::FixedOutput;
    use sha3::{Digest, Sha3_224};

    let mut hasher = Sha3_224::new();
    hasher.update(path.as_bytes());
    let digits = hasher.finalize_fixed();

    let digits = digits.as_slice();

    base32::encode(base32::Alphabet::Rfc4648 { padding: false }, digits)
}
