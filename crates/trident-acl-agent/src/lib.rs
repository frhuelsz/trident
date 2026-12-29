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
    nebraska::{Client, MachineId, NebraskaError, ReqwestTransport},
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
    check_nebraska_reachable_with_transport_factory(
        url,
        app_id,
        track,
        machine_id_source,
        ReqwestTransport::without_redirects,
    )
}

fn check_nebraska_reachable_with_transport_factory(
    url: &Url,
    app_id: &str,
    track: &str,
    machine_id_source: IdSource,
    transport_factory: impl FnOnce() -> Result<ReqwestTransport, NebraskaError>,
) -> Result<(), AgentError> {
    let machine_id = build_machine_id(machine_id_source)?;
    let transport = transport_factory().map_err(|err| AgentError::Nebraska(err.to_string()))?;
    let client = Client::with_transport(url.clone(), app_id, track, machine_id, transport);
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
    use mockito::{Matcher, Server};
    use url::Url;

    fn escape_regex_literal(value: &str) -> String {
        value
            .chars()
            .map(|ch| match ch {
                '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '^' | '$'
                | '|' => format!("\\{ch}"),
                other => other.to_string(),
            })
            .collect()
    }

    #[test]
    fn test_check_nebraska_reachable_posts_one_childless_app() {
        let mut server = Server::new();
        let expected_machine_id = IdSource::MachineIdHashed.produce_id().unwrap().to_string();
        let expected_body = format!(
            r#"(?s)<app appid="test" version="{fallback}" track="track" machineid="{machine_id}"/>"#,
            fallback = escape_regex_literal(FALLBACK_ALWAYS_VERSION),
            machine_id = escape_regex_literal(&expected_machine_id),
        );

        let omaha_mock = server
            .mock("POST", "/")
            .match_body(Matcher::Regex(expected_body))
            .with_status(200)
            .with_body(indoc! {r#"
                <?xml version="1.0" encoding="UTF-8"?>
                <response protocol="3.0" server="mock">
                    <daystart elapsed_seconds="0"/>
                    <app appid="test" status="ok"/>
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
    fn test_check_nebraska_reachable_succeeds_on_non_ok_app_statuses() {
        for status in [
            "error-unknownApplication",
            "error-updateInProgressOnInstance",
        ] {
            let mut server = Server::new();
            let omaha_mock = server
                .mock("POST", "/")
                .with_status(200)
                .with_body(format!(
                    r#"<?xml version="1.0" encoding="UTF-8"?><response protocol="3.0" server="mock"><app appid="test" status="{status}"/></response>"#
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
    fn test_check_nebraska_reachable_rejects_wrong_root_and_trailing_garbage() {
        for response in [
            r#"<?xml version="1.0" encoding="UTF-8"?><notresponse protocol="3.0" server="mock"><app appid="test" status="ok"/></notresponse>"#,
            r#"<?xml version="1.0" encoding="UTF-8"?><response protocol="3.0" server="mock"><app appid="test" status="ok"/></response>garbage"#,
        ] {
            let mut server = Server::new();
            let omaha_mock = server
                .mock("POST", "/")
                .with_status(200)
                .with_body(response)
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

            omaha_mock.assert();
        }
    }

    #[test]
    fn test_check_nebraska_reachable_fails_on_http_error() {
        for http_status in [400, 500] {
            let mut server = Server::new();
            let omaha_mock = server
                .mock("POST", "/")
                .with_status(http_status)
                .with_body(
                    r#"<?xml version="1.0" encoding="UTF-8"?><response protocol="3.0" server="mock"><app appid="test" status="ok"/></response>"#,
                )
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

            omaha_mock.assert();
        }
    }

    #[test]
    fn test_check_nebraska_reachable_does_not_follow_redirects() {
        for http_status in [307, 308] {
            let mut server = Server::new();
            let initial = server
                .mock("POST", "/")
                .with_status(http_status)
                .with_header("Location", "/next")
                .with_body(
                    r#"<?xml version="1.0" encoding="UTF-8"?><response protocol="3.0" server="mock"><app appid="test" status="ok"/></response>"#,
                )
                .expect(1)
                .create();
            let next = server
                .mock("POST", "/next")
                .with_status(200)
                .with_body(
                    r#"<?xml version="1.0" encoding="UTF-8"?><response protocol="3.0" server="mock"><app appid="test" status="ok"/></response>"#,
                )
                .expect(0)
                .create();

            let err = check_nebraska_reachable(
                &Url::parse(&server.url()).unwrap(),
                "test",
                "track",
                IdSource::MachineIdHashed,
            )
            .unwrap_err();
            assert!(matches!(err, AgentError::Nebraska(_)));

            initial.assert();
            next.assert();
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

    #[test]
    fn test_check_nebraska_reachable_maps_transport_initialization_error() {
        let err = check_nebraska_reachable_with_transport_factory(
            &Url::parse("https://nebraska.example/v1/update").unwrap(),
            "test",
            "track",
            IdSource::MachineIdHashed,
            || {
                Err(NebraskaError::Transport(
                    "forced initialization failure".to_string(),
                ))
            },
        )
        .unwrap_err();

        assert!(
            matches!(err, AgentError::Nebraska(ref message) if message.contains("forced initialization failure")),
            "got {err:?}"
        );
    }
}
