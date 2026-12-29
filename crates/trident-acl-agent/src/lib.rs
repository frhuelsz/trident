//! # trident-acl-agent
//!
//! trident-acl-agent is Trident's ACL update sidecar. By default it drives
//! Trident (stage/finalize/rollback/commit) through a Kubernetes node
//! annotation protocol ([`annotations`]); a one-shot `omaha-only` mode
//! ([`omahaonly`]) that calls Trident's combined `Update()` RPC once and
//! exits is also available as an explicit opt-out (see
//! `core::config::Mode`). Building blocks shared by both modes live in
//! [`core`].
//!
//! All Omaha/Nebraska protocol traffic (both `omaha-only` and annotation mode)
//! goes through the [`core::nebraska`] client module, a self-contained,
//! reusable implementation of the Nebraska/Omaha update protocol. It is usable
//! both by this crate's agent binary and by a future Trident ACL Agent that
//! orchestrates updates differently.

use semver::Version;
use url::Url;

use crate::core::{
    error::AgentError,
    nebraska::{Client, MachineId},
    version::FALLBACK_ALWAYS_VERSION,
};

pub use crate::core::{id::IdSource, nebraska};

pub mod annotations;
pub mod core;
pub mod omahaonly;

/// The version this agent reports to Nebraska as the updater's own version, for
/// [`core::nebraska::Client::new`].
///
/// Prefers the build-time `TRIDENT_VERSION` (the version the shipped product is
/// stamped with) over this crate's package version, which is not released
/// independently and is a placeholder. Nebraska itself ignores the value, so
/// this is for whoever reads the raw requests. It lives here, not in
/// [`core::nebraska`], because that module is a generic Omaha client: which
/// product is doing the updating is the caller's business.
pub const AGENT_VERSION: &str = match option_env!("TRIDENT_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

// Deliberately invalid sentinels, mirroring DEFAULT_NEBRASKA_ENDPOINT's
// `.invalid` domain trick: a deployment that forgets to configure (or
// override via the update-request annotation's `appId`/`track` fields) a
// real app_id/track fails loudly against Nebraska instead of silently
// querying a real-looking but wrong app/group.
pub const DEFAULT_NEBRASKA_APP_ID: &str = "00000000-0000-0000-0000-000000000000";
pub const DEFAULT_NEBRASKA_TRACK: &str = "unspecified";

/// Builds a validated [`MachineId`] from an [`IdSource`], translating the
/// crate's own machine-id/hostname read errors into a single [`AgentError`].
fn build_machine_id(source: IdSource) -> Result<MachineId, AgentError> {
    MachineId::new(source.produce_id()?).map_err(|err| AgentError::Nebraska(err.to_string()))
}

/// Checks that the Omaha/Nebraska server at `url` is reachable and speaking
/// the Omaha protocol by sending a childless app request. A well-formed
/// response with exactly one app matching `app_id` counts as reachable,
/// regardless of its app-level status. Unlike [`Client::check_for_update`],
/// this does not send an update check, ping, or event, and it is not meant to
/// decide whether an update is available.
pub fn check_nebraska_reachable(
    url: &Url,
    app_id: &str,
    track: &str,
    machine_id_source: IdSource,
) -> Result<(), AgentError> {
    let machine_id = build_machine_id(machine_id_source)?;
    let client = Client::for_connection_check(url.clone(), app_id, track, machine_id)
        .map_err(|err| AgentError::Nebraska(err.to_string()))?;
    client
        .check_connection(
            &Version::parse(FALLBACK_ALWAYS_VERSION)
                .expect("invariant: FALLBACK_ALWAYS_VERSION is valid semver"),
        )
        .map_err(|err| AgentError::Nebraska(err.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    use indoc::indoc;
    use mockito::{Matcher, Server};
    use url::Url;

    #[test]
    fn test_check_nebraska_reachable_sends_bare_app_and_accepts_error_status() {
        let mut server = Server::new();
        let expected_machine_id = IdSource::MachineIdHashed.produce_id().unwrap();

        let omaha_mock = server
            .mock("POST", "/")
            .match_body(Matcher::Regex(format!(
                r#"(?s).*<app appid="test" version="0\.0\.0" track="track" machineid="{expected_machine_id}"/>.*"#
            )))
            .with_status(200)
            .with_body(indoc! {r#"
                <?xml version="1.0" encoding="UTF-8"?>
                <?diagnostic probe?>
                <response protocol="3.0" server="mock">
                    <daystart elapsed_seconds="0"/>
                    <ignored detail="valid &amp; escaped"/>
                    <app appid="test" status="error-unknownApplication"/>
                </response>"#})
            .expect(1)
            .create();

        check_nebraska_reachable(
            &Url::parse(&server.url()).unwrap(),
            "test",
            "track",
            IdSource::MachineIdHashed,
        )
        .unwrap();

        omaha_mock.assert();
    }

    #[test]
    fn test_check_nebraska_reachable_succeeds_on_ok_app_status() {
        let mut server = Server::new();
        let omaha_mock = server
            .mock("POST", "/")
            .with_status(200)
            .with_body(
                r#"<response protocol="3.0" server="mock"><app appid="test" status="ok"/></response>"#,
            )
            .expect(1)
            .create();

        check_nebraska_reachable(
            &Url::parse(&server.url()).unwrap(),
            "test",
            "track",
            IdSource::MachineIdHashed,
        )
        .unwrap();

        omaha_mock.assert();
    }

    #[test]
    fn test_check_nebraska_reachable_accepts_non_ok_app_statuses() {
        for status in ["error-updateInProgressOnInstance", "error-madeUpStatus"] {
            let mut server = Server::new();
            let omaha_mock = server
                .mock("POST", "/")
                .with_status(200)
                .with_body(format!(
                    r#"<response><app appid="test" status="{status}"/></response>"#
                ))
                .expect(1)
                .create();

            check_nebraska_reachable(
                &Url::parse(&server.url()).unwrap(),
                "test",
                "track",
                IdSource::MachineIdHashed,
            )
            .unwrap();
            omaha_mock.assert();
        }
    }

    #[test]
    fn test_check_nebraska_reachable_fails_on_unexpected_response() {
        for body in [
            "<response protocol=\"3.0\" server=\"mock\"/>",
            r#"<response protocol="3.0" server="mock"><app appid="other" status="ok"/></response>"#,
            r#"<response protocol="3.0" server="mock"><app appid="test" status="ok"/><app appid="test" status="ok"/></response>"#,
            "<response",
            r#"<notresponse><app appid="test" status="ok"/></notresponse>"#,
            r#"<response><app appid="test" status="ok"/></response><"#,
            r#"<response><app appid="test" status="ok"/></response><other/>"#,
            r#"<response><app appid="test" status="ok"/></response>trailing"#,
            r#"<response><ignored attr="&bogus;"/><app appid="test" status="ok"/></response>"#,
            r#"<response><ignored><nested></ignored><app appid="test" status="ok"/></response>"#,
            r#"<?xml nonsense?><response><app appid="test" status="ok"/></response>"#,
            r#"<response><ignored attr="<"/><app appid="test" status="ok"/></response>"#,
            r#"<?xml version="1.0" nonsense="value"?><response><app appid="test" status="ok"/></response>"#,
            r#"<?XML version="1.0"?><response><app appid="test" status="ok"/></response>"#,
        ] {
            let mut server = Server::new();
            let omaha_mock = server
                .mock("POST", "/")
                .with_status(200)
                .with_body(body)
                .expect(1)
                .create();

            let err = check_nebraska_reachable(
                &Url::parse(&server.url()).unwrap(),
                "test",
                "track",
                IdSource::MachineIdHashed,
            )
            .unwrap_err();
            assert!(matches!(err, AgentError::Nebraska(_)), "got {err:?}");
            omaha_mock.assert();
        }
    }

    #[test]
    fn test_check_nebraska_reachable_does_not_follow_redirects() {
        use std::{
            io::{BufRead, BufReader, Read, Write},
            net::{TcpListener, TcpStream},
            thread,
            time::{Duration, Instant},
        };

        fn read_request(stream: TcpStream) -> String {
            let mut reader = BufReader::new(stream);
            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();
            let mut content_length = 0;
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                if header == "\r\n" {
                    break;
                }
                if let Some((name, value)) = header.split_once(':') {
                    if name.eq_ignore_ascii_case("content-length") {
                        content_length = value.trim().parse().unwrap();
                    }
                }
            }
            let mut body = vec![0; content_length];
            reader.read_exact(&mut body).unwrap();
            request_line.trim().to_string()
        }

        for status in [302, 303, 307] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let address = listener.local_addr().unwrap();
            let server = thread::spawn(move || {
                let mut requests = Vec::new();
                let deadline = Instant::now() + Duration::from_millis(500);
                while Instant::now() < deadline {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            requests.push(read_request(stream.try_clone().unwrap()));
                            let body = r#"<response><app appid="test" status="ok"/></response>"#;
                            let response = format!(
                                "HTTP/1.1 {status} Redirect\r\nLocation: /next\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                                body.len()
                            );
                            stream.write_all(response.as_bytes()).unwrap();
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(10));
                        }
                        Err(error) => panic!("listener failed: {error}"),
                    }
                }
                requests
            });

            let error = check_nebraska_reachable(
                &Url::parse(&format!("http://{address}/start")).unwrap(),
                "test",
                "track",
                IdSource::MachineIdHashed,
            )
            .unwrap_err();
            assert!(matches!(error, AgentError::Nebraska(_)), "got {error:?}");
            let requests = server.join().unwrap();
            assert_eq!(requests, ["POST /start HTTP/1.1"], "status={status}");
        }
    }

    #[test]
    fn test_check_nebraska_reachable_fails_on_http_error() {
        let mut server = Server::new();
        let omaha_mock = server.mock("POST", "/").with_status(500).expect(1).create();

        let err = check_nebraska_reachable(
            &Url::parse(&server.url()).unwrap(),
            "test",
            "track",
            IdSource::MachineIdHashed,
        )
        .unwrap_err();
        assert!(matches!(err, AgentError::Nebraska(_)), "got {err:?}");
        omaha_mock.assert();
    }

    #[test]
    fn test_check_nebraska_reachable_fails_on_transport_error() {
        let err = check_nebraska_reachable(
            // Port 0 never accepts a connection.
            &Url::parse("http://127.0.0.1:0/").unwrap(),
            "test",
            "track",
            IdSource::MachineIdHashed,
        )
        .unwrap_err();
        assert!(matches!(err, AgentError::Nebraska(_)));
    }
}
