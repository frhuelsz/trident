use std::{fs, path::Path};

use anyhow::{Context, Error};

use sysdefs::osuuid::OsUuid;

const PRODUCT_UUID_FILE: &str = "/sys/class/dmi/id/product_uuid";

/// Reads the local DMI product UUID, trimming surrounding whitespace.
pub fn read() -> Result<OsUuid, Error> {
    read_inner(PRODUCT_UUID_FILE)
}

fn read_inner(path: impl AsRef<Path>) -> Result<OsUuid, Error> {
    let path = path.as_ref();
    let contents = fs::read_to_string(path)
        .with_context(|| format!("Failed to read product UUID from '{}'", path.display()))?;
    Ok(OsUuid::from(contents.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_and_trims_product_uuid() {
        let dir = tempfile::tempdir().expect("failed to create temp dir");
        let path = dir.path().join("product_uuid");
        fs::write(&path, " \t1234-abcd\n ").expect("failed to write test file");

        assert_eq!(
            read_inner(&path)
                .expect("should read product UUID")
                .to_string(),
            "1234-abcd"
        );
    }

    #[test]
    fn missing_product_uuid_has_path_context() {
        let dir = tempfile::tempdir().expect("failed to create temp dir");
        let path = dir.path().join("missing-product-uuid");

        let error = read_inner(&path).expect_err("missing file must fail");
        assert!(error.to_string().contains(&path.display().to_string()));
    }
}
