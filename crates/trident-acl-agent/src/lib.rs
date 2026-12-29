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
    nebraska::{Client, MachineId, ReqwestTransport},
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
/// the Omaha protocol, without treating any app-level result (including a
/// non-OK app/update-check status) as a failure. Unlike
/// [`Client::check_for_update`], this only fails on network/transport
/// problems or a response that isn't well-formed Omaha XML -- it's meant for
/// a pure "can we talk to this server at all" check (e.g.
/// `--validate-connection nebraska`), not for deciding whether an update is
/// available.
pub fn check_nebraska_reachable(
    url: &Url,
    app_id: &str,
    track: &str,
    machine_id_source: IdSource,
) -> Result<(), AgentError> {
    let machine_id = build_machine_id(machine_id_source)?;
    let client = Client::with_transport(
        url.clone(),
        app_id,
        track,
        machine_id,
        ReqwestTransport::for_reachability(),
    );
    match client.check_reachable(
        &Version::parse(FALLBACK_ALWAYS_VERSION)
            .expect("invariant: FALLBACK_ALWAYS_VERSION is valid semver"),
    ) {
        Ok(_) => Ok(()),
        Err(err) => Err(AgentError::Nebraska(err.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use indoc::indoc;
    use mockito::Matcher;
    use mockito::Server;
    use url::Url;

    fn sole_app_request_matcher() -> Matcher {
        let machine_id = build_machine_id(IdSource::MachineIdHashed).unwrap();
        Matcher::Regex(format!(
            r#"(?s)^<\?xml version="1\.0" encoding="UTF-8"\?><request protocol="3\.0" ismachine="1" sessionid="[0-9a-f-]+"><os platform="linux" version="0\.0\.0" arch="(?:amd64|aarch64)"/><app appid="test" version="0\.0\.0" track="track" machineid="{}"/></request>$"#,
            machine_id
        ))
    }

    #[test]
    fn test_check_nebraska_reachable_posts_one_self_closing_app_and_accepts_ok() {
        let mut server = Server::new();

        let omaha_mock = server
            .mock("POST", "/")
            .match_body(sole_app_request_matcher())
            .with_status(200)
            .with_body(indoc! {r#"
                <?xml version="1.0" encoding="UTF-8"?>
                <response protocol="3.0" server="mock">
                    <app appid="test" status="ok"></app>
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
    fn test_check_nebraska_reachable_succeeds_on_error_app_status() {
        let mut server = Server::new();

        let omaha_mock = server
            .mock("POST", "/")
            .match_body(sole_app_request_matcher())
            .with_status(200)
            .with_body(indoc! {r#"
                <?xml version="1.0" encoding="UTF-8"?>
                <response protocol="3.0" server="mock">
                    <app appid="test" status="error-unknownApplication"></app>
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
    fn test_check_nebraska_reachable_accepts_matching_app_with_doctype() {
        let mut server = Server::new();
        let omaha_mock = server
            .mock("POST", "/")
            .match_body(sole_app_request_matcher())
            .with_status(200)
            .with_body(indoc! {r#"
                <?xml version="1.0"?>
                <!DOCTYPE response>
                <response protocol="3.0" server="mock">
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
    fn test_check_nebraska_reachable_accepts_xml_references_and_harmless_doctypes() {
        for body in [
            indoc! {r#"
                <?xml version="1.0"?>
                <response protocol="3.0"><note>foo &amp; bar</note><app appid="test" status="error-unknownApplication"/></response>"#},
            indoc! {r#"
                <?xml version="1.0"?>
                <response protocol="3.0"><note>foo &#38; bar</note><app appid="test" status="error-unknownApplication"/></response>"#},
            indoc! {r#"
                <?xml version="1.0"?>
                <!DOCTYPE response [<!-- entity -->]>
                <response protocol="3.0"><app appid="test" status="error-unknownApplication"/></response>"#},
            indoc! {r#"
                <?xml version="1.0"?>
                <!DOCTYPE response SYSTEM "entity.dtd">
                <response protocol="3.0"><app appid="test" status="error-unknownApplication"/></response>"#},
        ] {
            let mut server = Server::new();
            let omaha_mock = server
                .mock("POST", "/")
                .match_body(sole_app_request_matcher())
                .with_status(200)
                .with_body(body)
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
    fn test_check_nebraska_reachable_fails_on_http_error() {
        let mut server = Server::new();
        let mock = server
            .mock("POST", "/")
            .with_status(503)
            .with_body("unavailable")
            .expect(1)
            .create();

        let err = check_nebraska_reachable(
            &Url::parse(&server.url()).unwrap(),
            "test",
            "track",
            IdSource::MachineIdHashed,
        )
        .unwrap_err();

        assert!(matches!(err, AgentError::Nebraska(_)));
        mock.assert();
    }

    #[test]
    fn test_check_nebraska_reachable_does_not_follow_redirect() {
        let mut server = Server::new();
        let source = server
            .mock("POST", "/")
            .match_body(sole_app_request_matcher())
            .with_status(307)
            .with_header("Location", "/redirected")
            .expect(1)
            .create();
        let redirected = server.mock("POST", "/redirected").expect(0).create();

        let err = check_nebraska_reachable(
            &Url::parse(&server.url()).unwrap(),
            "test",
            "track",
            IdSource::MachineIdHashed,
        )
        .unwrap_err();

        assert!(matches!(err, AgentError::Nebraska(_)));
        source.assert();
        redirected.assert();
    }

    #[test]
    fn test_check_nebraska_reachable_fails_on_malformed_unexpected_and_mismatched_apps() {
        for (body, name) in [
            ("not xml", "malformed"),
            (
                r#"<?xml version="1.0"?><notresponse><app appid="test" status="ok"></app></notresponse>"#,
                "wrong root",
            ),
            (
                r#"<?xml version="1.0"?><response protocol="3.0"></response>"#,
                "missing",
            ),
            (
                r#"<?xml version="1.0"?><response protocol="3.0"><app appid="other" status="ok"></app></response>"#,
                "mismatched",
            ),
            (
                r#"<?xml version="1.0"?><response protocol="3.0"><app appid="test" status="ok"></app><app appid="test" status="error-unknownApplication"></app></response>"#,
                "multiple",
            ),
            (
                r#"<?xml version="1.0"?><response protocol="3.0"><app appid="test" status="ok"></app></response>junk"#,
                "trailing text",
            ),
            (
                r#"<?xml version="1.0"?><response protocol="3.0"><app appid="test" status="ok"></app></response><other/>"#,
                "second root",
            ),
            (
                r#"<?xml version="1.0"?><response protocol="3.0"><app appid="test" status="ok"></app></response><broken"#,
                "truncated trailing element",
            ),
            (
                r#"<!DOCTYPE response [<!ENTITY custom "unsafe">]><response protocol="3.0"><note>&custom;</note><app appid="test" status="ok"/></response>"#,
                "custom entity",
            ),
        ] {
            let mut server = Server::new();
            let mock = server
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

            assert!(
                matches!(err, AgentError::Nebraska(_)),
                "{name} response returned {err:?}"
            );
            mock.assert();
        }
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
