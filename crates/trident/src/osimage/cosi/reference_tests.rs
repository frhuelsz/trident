use std::{
    io::{Cursor, Write},
    time::Duration,
};

use super::*;
use tar::{Builder, Header};
use tempfile::NamedTempFile;
use trident_api::primitives::hash::Sha384Hash;
use uuid::Uuid;

fn duplicate_path_tarball() -> Vec<u8> {
    let mut archive = Builder::new(Vec::new());
    for (path, data) in [
        ("duplicate.txt", b"first".as_slice()),
        ("duplicate.txt", b"second".as_slice()),
        ("target.txt", b"target".as_slice()),
    ] {
        let mut header = Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_cksum();
        archive.append_data(&mut header, path, data).unwrap();
    }
    archive.finish().unwrap();
    archive.into_inner().unwrap()
}

#[test]
fn test_read_entries_until_file_duplicate() {
    let result = read_entries_until_file("target.txt", Cursor::new(duplicate_path_tarball()));
    let error = result.expect_err("duplicate archive member must fail");
    assert!(
        format!("{error:#}").contains("Found multiple entries in COSI file with path"),
        "unexpected error: {error:#}"
    );
}

#[test]
fn test_get_file_reader_duplicate() {
    let tarball = duplicate_path_tarball();
    let mut file = NamedTempFile::new().unwrap();
    file.write_all(&tarball).unwrap();
    let source = Url::from_file_path(file.path()).unwrap();
    let reader = FileReader::new(&source, Duration::from_secs(5)).unwrap();
    let mut cosi = Cosi {
        source,
        metadata: CosiMetadata {
            version: KnownMetadataVersion::V1_0.as_version(),
            id: Some(Uuid::new_v4()),
            os_arch: sysdefs::arch::SystemArchitecture::Amd64,
            os_release: osutils::osrelease::OsRelease::default(),
            os_packages: None,
            images: vec![],
            bootloader: None,
            disk: None,
            compression: Default::default(),
        },
        reader,
        metadata_sha384: Sha384Hash::from("0".repeat(96)),
        entries: CosiEntries::default(),
        gpt: None,
    };

    let result = cosi.get_file_reader("target.txt");
    let Err(error) = result else {
        panic!("lazy scan must reject duplicate members");
    };
    assert!(
        format!("{error:#}").contains("Found multiple entries in COSI file with path"),
        "unexpected error: {error:#}"
    );
}
