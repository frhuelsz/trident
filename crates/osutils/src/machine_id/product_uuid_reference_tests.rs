use sysdefs::osuuid::OsUuid;

use super::read_product_uuid_inner;

#[test]
fn read_product_uuid_inner_trims_uuid() {
    let dir = tempfile::tempdir().expect("failed to create temp dir");
    let path = dir.path().join("product_uuid");
    std::fs::write(&path, " 12345678-1234-1234-1234-123456789abc \n")
        .expect("failed to write test UUID");

    assert_eq!(
        read_product_uuid_inner(&path).expect("should read product UUID"),
        OsUuid::from("12345678-1234-1234-1234-123456789abc")
    );
}

#[test]
fn read_product_uuid_inner_missing_file_errors() {
    let dir = tempfile::tempdir().expect("failed to create temp dir");
    let path = dir.path().join("missing-product-uuid");

    read_product_uuid_inner(path).unwrap_err();
}
