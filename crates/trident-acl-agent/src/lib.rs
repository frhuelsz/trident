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
    nebraska::{Client, MachineId, Transport},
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

fn check_nebraska_reachable_with_client<T: Transport>(
    client: &Client<T>,
    current_version: &Version,
) -> Result<(), AgentError> {
    client
        .check_reachable(current_version)
        .map_err(|err| AgentError::Nebraska(err.to_string()))
}

/// Checks that the Omaha/Nebraska server at `url` is reachable and speaking
/// the Omaha protocol, without treating any app-level result (including a
/// non-OK app status) as a failure. It sends a childless app identity request,
/// without requesting an update, pinging, or reporting an event. This is meant
/// for a pure "can we talk to this server at all" check (e.g.
/// `--validate-connection nebraska`), not for deciding whether an update is
/// available.
pub fn check_nebraska_reachable(
    url: &Url,
    app_id: &str,
    track: &str,
    machine_id_source: IdSource,
) -> Result<(), AgentError> {
    let machine_id = build_machine_id(machine_id_source)?;
    let client = Client::new(url.clone(), app_id, track, machine_id);
    check_nebraska_reachable_with_client(
        &client,
        &Version::parse(FALLBACK_ALWAYS_VERSION)
            .expect("invariant: FALLBACK_ALWAYS_VERSION is valid semver"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::{cell::Cell, rc::Rc};

    use crate::core::nebraska::NebraskaError;
    use mockito::{Matcher, Server};
    use url::Url;

    #[test]
    fn test_check_nebraska_reachable_posts_childless_app_and_accepts_ok_status() {
        let mut server = Server::new();

        let omaha_mock = server
            .mock("POST", "/")
            .match_body(Matcher::Regex(
                r#"(?s).*<app appid="test" version="[^"]+" track="track" machineid="[^"]+"/>.*"#
                    .to_string(),
            ))
            .with_status(200)
            .with_body(r#"<response protocol="3.0" server="mock"><app appid="test" status="ok"/></response>"#)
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
    fn test_check_nebraska_reachable_accepts_non_ok_app_status() {
        assert_reachable_response(
            r#"<response protocol="3.0" server="mock"><app appid="test" status="error-unknownApplication"/></response>"#,
        );
    }

    fn assert_reachable_response(response: &str) {
        let mut server = Server::new();
        let omaha_mock = server
            .mock("POST", "/")
            .with_status(200)
            .with_body(response)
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

    fn assert_error_response(status: usize, response: &str) {
        let mut server = Server::new();
        let omaha_mock = server
            .mock("POST", "/")
            .with_status(status)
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

    #[test]
    fn test_check_nebraska_reachable_fails_on_http_error() {
        assert_error_response(
            500,
            r#"<response protocol="3.0" server="mock"><app appid="test" status="ok"/></response>"#,
        );
    }

    #[test]
    fn test_check_nebraska_reachable_fails_on_malformed_xml() {
        assert_error_response(200, "<response>");
    }

    #[test]
    fn test_check_nebraska_reachable_fails_when_response_has_no_app() {
        assert_error_response(
            200,
            r#"<response protocol="3.0" server="mock"><daystart elapsed_seconds="0"/></response>"#,
        );
    }

    #[test]
    fn test_check_nebraska_reachable_fails_on_app_id_mismatch() {
        assert_error_response(
            200,
            r#"<response protocol="3.0" server="mock"><app appid="other" status="ok"/></response>"#,
        );
    }

    #[test]
    fn test_check_nebraska_reachable_fails_on_multiple_apps() {
        assert_error_response(
            200,
            r#"<response protocol="3.0" server="mock"><app appid="test" status="ok"/><app appid="test" status="ok"/></response>"#,
        );
    }

    #[test]
    fn test_check_nebraska_reachable_fails_on_real_transport_error() {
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
    fn test_check_nebraska_reachable_maps_counted_transport_failure() {
        struct CountingTransport(Rc<Cell<usize>>);

        impl Transport for CountingTransport {
            fn post_xml(&self, _endpoint: &Url, _body: &[u8]) -> Result<String, NebraskaError> {
                self.0.set(self.0.get() + 1);
                Err(NebraskaError::Transport("connection failed".to_string()))
            }
        }

        let calls = Rc::new(Cell::new(0));
        let client = Client::with_transport(
            Url::parse("http://nebraska.example/").unwrap(),
            "test",
            "track",
            MachineId::new("machine-id").unwrap(),
            CountingTransport(Rc::clone(&calls)),
        );
        let result = check_nebraska_reachable_with_client(
            &client,
            &Version::parse(FALLBACK_ALWAYS_VERSION)
                .expect("invariant: FALLBACK_ALWAYS_VERSION is valid semver"),
        );

        assert!(matches!(result, Err(AgentError::Nebraska(_))));
        assert_eq!(calls.get(), 1);
    }
}
