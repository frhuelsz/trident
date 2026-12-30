use super::*;
use std::io::Read;

#[test]
fn inverted_range_has_zero_size_without_changing_valid_range_sizes() {
    let url = Url::parse("http://127.0.0.1:1/should-not-be-contacted").unwrap();
    let empty = HttpSubFile::new(url.clone(), 10, 5);
    assert_eq!(empty.size(), 0);

    assert_eq!(HttpSubFile::new(url.clone(), 3, 3).size(), 1);
    assert_eq!(HttpSubFile::new(url, 3, 5).size(), 3);
}

#[test]
fn repeated_reads_of_inverted_range_return_eof_without_request() {
    let mut server = mockito::Server::new();
    let mock = server
        .mock("GET", "/empty.bin")
        .with_status(200)
        .with_header("content-length", "1")
        .with_body("x")
        .expect(0)
        .create();

    let url = Url::parse(&server.url())
        .unwrap()
        .join("/empty.bin")
        .unwrap();
    let mut subfile = HttpSubFile::new(url, 10, 5);
    let mut buf = [0_u8; 16];

    assert_eq!(subfile.read(&mut buf).unwrap(), 0);
    assert_eq!(subfile.read(&mut buf).unwrap(), 0);
    mock.assert();
}
