//! Thin Kubernetes client wrapper for trident-acl-agent's node self-patching
//! protocol.
//!
//! Implements the Node get/watch/patch access.
//!
//! The design calls for get/patch access to exactly one Node object.
//! Node changes are observed via the Kubernetes watch API (`kube::runtime::watcher`)
//! rather than polling, so annotation updates are delivered promptly and without
//! placing repeated load on the API server. `watch_poll_interval` only
//! bounds the watch request's `timeoutSeconds` (see
//! [`NodeClient::watch_node`]) - it floors how long a healthy watch
//! connection is held open before a routine reconnect, and how often the
//! fake test API server needs to support being polled if it does not
//! support real watches. It does not influence reconnect/backoff timing
//! after a dropped or failed watch; that is governed entirely by
//! `kube::runtime::watcher`'s built-in `default_backoff()`.

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use anyhow::{Context, Error};
use futures::{stream::BoxStream, StreamExt, TryStreamExt};
use k8s_openapi::api::core::v1::Node;
use kube::{
    api::{Patch, PatchParams},
    config::{KubeConfigOptions, Kubeconfig},
    error::ErrorResponse,
    runtime::{
        watcher::{self, Error as WatchError},
        WatchStreamExt,
    },
    Api, Client, Config, Error as KubeError,
};
use log::warn;
use reqwest::StatusCode;
use serde_json::json;
use sysdefs::osuuid::OsUuid;
use thiserror::Error;

use osutils::machine_id;

use crate::core::config::KubernetesConfig;

/// Floor for the Kubernetes watch request's `timeoutSeconds`, decoupled from
/// `poll_interval` (see [`NodeClient::watch_node`]). Sits comfortably under
/// typical apiserver request-timeout defaults (~300s) while avoiding
/// reconnect churn on an otherwise-healthy watch.
const WATCH_TIMEOUT_SECS: u32 = 290;

#[derive(Debug, Error)]
pub enum K8sClientError {
    #[error("failed to build Kubernetes client config: {0}")]
    Config(#[from] Error),
    #[error("node object no longer exists")]
    NodeGone,
    #[error("failed Kubernetes API call: {0}")]
    Api(#[source] KubeError),
    #[error("Kubernetes watch stream failed: {0}")]
    Watch(#[from] WatchError),
}

#[derive(Clone)]
pub struct NodeClient {
    api: Api<Node>,
    poll_interval: Duration,
    cluster_url: String,
    validate_node_uuid: bool,
    uuid_reader: Arc<dyn Fn() -> Result<OsUuid, Error> + Send + Sync>,
}

impl NodeClient {
    pub async fn new(config: &KubernetesConfig) -> Result<Self, K8sClientError> {
        let client_config = load_client_config(config).await?;
        let cluster_url = client_config.cluster_url.to_string();
        let client = Client::try_from(client_config).map_err(Error::new)?;
        Ok(Self {
            api: Api::all(client),
            poll_interval: config.watch_poll_interval,
            cluster_url,
            validate_node_uuid: config.validate_node_uuid,
            uuid_reader: Arc::new(machine_id::read_product_uuid),
        })
    }

    pub fn cluster_url(&self) -> &str {
        &self.cluster_url
    }

    pub async fn get_node(&self, name: &str) -> Result<Node, K8sClientError> {
        let node = self.api.get(name).await.map_err(map_kube_error)?;
        if self.validate_node_uuid {
            verify_node_identity(&node, name, (self.uuid_reader)())?;
        }
        Ok(node)
    }

    pub async fn patch_node_labels(
        &self,
        name: &str,
        labels: BTreeMap<String, String>,
    ) -> Result<Node, K8sClientError> {
        let patch = json!({ "metadata": { "labels": labels } });
        self.api
            .patch(name, &PatchParams::default(), &Patch::Merge(&patch))
            .await
            .map_err(map_kube_error)
    }

    pub async fn patch_node_annotations(
        &self,
        name: &str,
        annotations: BTreeMap<String, String>,
    ) -> Result<Node, K8sClientError> {
        let patch = json!({ "metadata": { "annotations": annotations } });
        self.api
            .patch(name, &PatchParams::default(), &Patch::Merge(&patch))
            .await
            .map_err(map_kube_error)
    }

    pub async fn patch_node_metadata(
        &self,
        name: &str,
        labels: BTreeMap<String, Option<String>>,
        annotations: BTreeMap<String, Option<String>>,
    ) -> Result<Node, K8sClientError> {
        let patch = json!({
            "metadata": {
                "labels": labels,
                "annotations": annotations,
            }
        });
        self.api
            .patch(name, &PatchParams::default(), &Patch::Merge(&patch))
            .await
            .map_err(map_kube_error)
    }

    pub fn watch_node(&self, name: String) -> BoxStream<'static, Result<Node, K8sClientError>> {
        // The watch request's timeoutSeconds bounds how long the API server
        // holds the connection open before closing it, at which point
        // `kube::runtime::watcher` reconnects. `poll_interval` defaults to a
        // couple of seconds (fine for a fallback-polling cadence), so using
        // it directly here would force a reconnect every couple of seconds
        // even on a perfectly healthy watch. Floor the request timeout at
        // WATCH_TIMEOUT_SECS instead, while still honoring a larger
        // configured `poll_interval` if one is ever set. Note this only
        // affects the cadence of routine reconnects on a healthy watch -
        // `default_backoff()` below (not `poll_interval`) governs
        // retry/backoff timing after a dropped or failed watch.
        let timeout_secs = self
            .poll_interval
            .as_secs()
            .max(u64::from(WATCH_TIMEOUT_SECS)) as u32;
        let watcher_config = watcher::Config::default()
            .fields(&format!("metadata.name={name}"))
            .timeout(timeout_secs);

        let validate_node_uuid = self.validate_node_uuid;
        let uuid_reader = Arc::clone(&self.uuid_reader);
        watcher::watcher(self.api.clone(), watcher_config)
            .default_backoff()
            .touched_objects()
            .map_err(map_watch_error)
            .map(move |result| {
                result.and_then(|node| {
                    if validate_node_uuid {
                        verify_node_identity(&node, &name, uuid_reader())?;
                    }
                    Ok(node)
                })
            })
            .boxed()
    }
}

fn verify_node_identity(
    node: &Node,
    name: &str,
    local_uuid: Result<OsUuid, anyhow::Error>,
) -> Result<(), K8sClientError> {
    let local_uuid = match local_uuid {
        Ok(local_uuid) => local_uuid.to_string(),
        Err(error) => {
            warn!(
                "could not read local product UUID; skipping identity check for Kubernetes Node {name}: {error:#}"
            );
            return Ok(());
        }
    };
    if local_uuid.trim().is_empty() {
        return Ok(());
    }

    let Some(node_uuid) = node
        .status
        .as_ref()
        .and_then(|status| status.node_info.as_ref())
        .map(|node_info| node_info.system_uuid.as_str())
    else {
        return Ok(());
    };
    if node_uuid.is_empty() {
        return Ok(());
    }

    if node_uuid.eq_ignore_ascii_case(&local_uuid) {
        Ok(())
    } else {
        warn!(
            "Kubernetes Node {name} has systemUUID {node_uuid:?}, which does not match local product UUID {local_uuid:?}; treating it as gone"
        );
        Err(K8sClientError::NodeGone)
    }
}

/// True if `resp` represents a Kubernetes API 404 (Not Found).
fn is_not_found_response(resp: &ErrorResponse) -> bool {
    resp.code == StatusCode::NOT_FOUND.as_u16()
}

/// True if `err` is a Kubernetes API error wrapping a 404 (Not Found).
fn is_not_found(err: &KubeError) -> bool {
    matches!(err, KubeError::Api(resp) if is_not_found_response(resp))
}

fn map_kube_error(err: KubeError) -> K8sClientError {
    if is_not_found(&err) {
        K8sClientError::NodeGone
    } else {
        K8sClientError::Api(err)
    }
}

/// The watch path can fail three different ways (initial list, a watch-event
/// error body, or a dropped watch connection), each wrapping either a bare
/// ErrorResponse or a full kube_client::Error. A Node 404 can surface through
/// any of them (e.g. the node is deleted mid-watch, or the initial LIST used
/// to seed the watch 404s). Treat all three the same way map_kube_error
/// treats a direct API 404: classify as NodeGone so is_node_gone_error() can
/// route it into await_node_recreation() instead of retrying it indefinitely
/// via default_backoff().
fn map_watch_error(err: WatchError) -> K8sClientError {
    let is_404 = match &err {
        WatchError::WatchError(resp) => is_not_found_response(resp),
        WatchError::WatchFailed(e)
        | WatchError::InitialListFailed(e)
        | WatchError::WatchStartFailed(e) => is_not_found(e),
        WatchError::NoResourceVersion => false,
    };
    if is_404 {
        K8sClientError::NodeGone
    } else {
        K8sClientError::Watch(err)
    }
}

async fn load_client_config(config: &KubernetesConfig) -> Result<Config, Error> {
    let path = config.kubeconfig.as_path();
    let kubeconfig = Kubeconfig::read_from(path)
        .with_context(|| format!("failed to read kubeconfig {}", path.display()))?;
    let mut client_config =
        Config::from_custom_kubeconfig(kubeconfig, &KubeConfigOptions::default()).await?;
    if let Some(api_server) = &config.api_server {
        client_config.cluster_url = api_server.as_str().parse()?;
    }
    Ok(client_config)
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::{
        collections::VecDeque,
        sync::{
            atomic::{AtomicUsize, Ordering},
            Mutex,
        },
    };
    use tokio::time::{timeout, Duration};

    const TEST_TIMEOUT: Duration = Duration::from_secs(5);

    fn node(system_uuid: Option<&str>) -> Node {
        let mut value = serde_json::json!({"metadata": {"name": "node-a"}});
        if let Some(system_uuid) = system_uuid {
            value["status"] = serde_json::json!({
                "nodeInfo": {"systemUUID": system_uuid}
            });
        }
        serde_json::from_value(value).unwrap()
    }

    fn matching_uuid_reader(
        value: &str,
        count: Arc<AtomicUsize>,
    ) -> Arc<dyn Fn() -> Result<OsUuid, Error> + Send + Sync> {
        let value = OsUuid::from(value);
        Arc::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(value.clone())
        })
    }

    fn sequenced_uuid_reader(
        values: Vec<Result<OsUuid, String>>,
        count: Arc<AtomicUsize>,
    ) -> Arc<dyn Fn() -> Result<OsUuid, Error> + Send + Sync> {
        let values = Arc::new(Mutex::new(
            values
                .into_iter()
                .map(|value| value.map_err(Error::msg))
                .collect::<VecDeque<_>>(),
        ));
        Arc::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
            values
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Err(Error::msg("UUID reader called too many times")))
        })
    }

    async fn client_for_server(
        server_url: &str,
        validate_node_uuid: bool,
        uuid_reader: Arc<dyn Fn() -> Result<OsUuid, Error> + Send + Sync>,
    ) -> (NodeClient, tempfile::TempDir) {
        let temp_dir = tempfile::tempdir().unwrap();
        let kubeconfig_path = temp_dir.path().join("kubeconfig");
        std::fs::write(
            &kubeconfig_path,
            format!(
                "apiVersion: v1\nkind: Config\nclusters:\n- name: fake\n  cluster:\n    server: {server_url}\ncontexts:\n- name: fake\n  context:\n    cluster: fake\n    user: fake\ncurrent-context: fake\nusers:\n- name: fake\n  user:\n    token: test-token\n"
            ),
        )
        .unwrap();
        let config = KubernetesConfig {
            kubeconfig: kubeconfig_path,
            validate_node_uuid,
            ..KubernetesConfig::default()
        };
        let mut client = NodeClient::new(&config).await.unwrap();
        client.uuid_reader = uuid_reader;
        (client, temp_dir)
    }

    fn fake_node_json(system_uuid: &str) -> String {
        serde_json::json!({
            "apiVersion": "v1",
            "kind": "Node",
            "metadata": {"name": "node-a", "resourceVersion": "1"},
            "status": {"nodeInfo": {"systemUUID": system_uuid}}
        })
        .to_string()
    }

    fn fake_node_list_json(system_uuid: &str) -> String {
        serde_json::json!({
            "apiVersion": "v1",
            "kind": "NodeList",
            "metadata": {"resourceVersion": "1"},
            "items": [serde_json::from_str::<serde_json::Value>(
                &fake_node_json(system_uuid)
            ).unwrap()]
        })
        .to_string()
    }

    fn fake_watch_event(event_type: &str, system_uuid: &str) -> String {
        format!(
            "{}\n",
            serde_json::json!({
                "type": event_type,
                "object": serde_json::from_str::<serde_json::Value>(
                    &fake_node_json(system_uuid)
                ).unwrap()
            })
        )
    }

    fn error_response(code: u16) -> ErrorResponse {
        ErrorResponse {
            status: "Failure".to_string(),
            message: if code == 404 {
                "nodes \"n\" not found".to_string()
            } else {
                "forbidden".to_string()
            },
            reason: if code == 404 {
                "NotFound".to_string()
            } else {
                "Forbidden".to_string()
            },
            code,
        }
    }

    #[test]
    fn maps_404_to_node_gone() {
        let err = KubeError::Api(error_response(404));

        assert!(matches!(map_kube_error(err), K8sClientError::NodeGone));
    }

    #[test]
    fn leaves_other_api_errors_as_api() {
        let err = KubeError::Api(error_response(403));

        assert!(matches!(map_kube_error(err), K8sClientError::Api(_)));
    }

    #[test]
    fn maps_watch_error_404_to_node_gone() {
        let err = WatchError::WatchError(error_response(404));

        assert!(matches!(map_watch_error(err), K8sClientError::NodeGone));
    }

    #[test]
    fn maps_watch_failed_404_to_node_gone() {
        let err = WatchError::WatchFailed(KubeError::Api(error_response(404)));

        assert!(matches!(map_watch_error(err), K8sClientError::NodeGone));
    }

    #[test]
    fn maps_initial_list_failed_404_to_node_gone() {
        let err = WatchError::InitialListFailed(KubeError::Api(error_response(404)));

        assert!(matches!(map_watch_error(err), K8sClientError::NodeGone));
    }

    #[test]
    fn leaves_other_watch_errors_as_watch() {
        let err = WatchError::WatchError(error_response(403));

        assert!(matches!(map_watch_error(err), K8sClientError::Watch(_)));
    }

    #[test]
    fn leaves_other_watch_failed_as_watch() {
        let err = WatchError::WatchFailed(KubeError::Api(error_response(403)));

        assert!(matches!(map_watch_error(err), K8sClientError::Watch(_)));
    }

    #[test]
    fn verify_node_identity_skips_unavailable_identity_data() {
        let unavailable = anyhow::anyhow!("DMI data is unavailable");
        assert!(verify_node_identity(&node(Some("abc")), "node-a", Err(unavailable)).is_ok());
        assert!(verify_node_identity(&node(Some("abc")), "node-a", Ok(OsUuid::from(""))).is_ok());
        assert!(
            verify_node_identity(&node(Some("abc")), "node-a", Ok(OsUuid::from(" \t "))).is_ok()
        );
        assert!(verify_node_identity(&node(None), "node-a", Ok(OsUuid::from("abc"))).is_ok());
        assert!(verify_node_identity(&node(Some("")), "node-a", Ok(OsUuid::from("abc"))).is_ok());

        let missing_node_info: Node = serde_json::from_value(serde_json::json!({
            "metadata": {"name": "node-a"},
            "status": {}
        }))
        .unwrap();
        assert!(
            verify_node_identity(&missing_node_info, "node-a", Ok(OsUuid::from("abc"))).is_ok()
        );
    }

    #[test]
    fn verify_node_identity_matches_ascii_case_insensitively() {
        let uuid = "1234-abcd";
        assert!(
            verify_node_identity(&node(Some("1234-ABCD")), "node-a", Ok(OsUuid::from(uuid)))
                .is_ok()
        );
        assert!(verify_node_identity(
            &node(Some("1234-AbCd")),
            "node-a",
            Ok(OsUuid::from("1234-ABCD"))
        )
        .is_ok());
        assert!(verify_node_identity(
            &node(Some("12345678-1234-1234-1234-123456789ABC")),
            "node-a",
            Ok(OsUuid::from("12345678-1234-1234-1234-123456789abc"))
        )
        .is_ok());
    }

    #[test]
    fn verify_node_identity_returns_node_gone_for_nonempty_mismatches() {
        for (node_uuid, local_uuid) in [
            ("different", "expected"),
            ("   ", "expected"),
            (" abc", "abc"),
            ("abc ", "abc"),
            ("abc", " abc"),
            ("abc", "abc "),
        ] {
            let result = verify_node_identity(
                &node(Some(node_uuid)),
                "node-a",
                Ok(OsUuid::from(local_uuid)),
            );
            assert!(
                matches!(result, Err(K8sClientError::NodeGone)),
                "got {result:?}"
            );
        }
    }

    #[tokio::test]
    async fn get_node_validates_identity_only_when_enabled() {
        let mut server = mockito::Server::new_async().await;
        let mock = server
            .mock("GET", "/api/v1/nodes/node-a")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(fake_node_json("wrong-uuid"))
            .create_async()
            .await;

        let reads = Arc::new(AtomicUsize::new(0));
        let (client, _temp_dir) = client_for_server(
            &server.url(),
            true,
            matching_uuid_reader("local-uuid", Arc::clone(&reads)),
        )
        .await;
        let error = client.get_node("node-a").await.unwrap_err();
        assert!(matches!(error, K8sClientError::NodeGone), "got {error:?}");
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn get_node_returns_a_matching_node_when_validation_is_enabled() {
        let mut server = mockito::Server::new_async().await;
        let mock = server
            .mock("GET", "/api/v1/nodes/node-a")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(fake_node_json("local-uuid"))
            .create_async()
            .await;

        let reads = Arc::new(AtomicUsize::new(0));
        let (client, _temp_dir) = client_for_server(
            &server.url(),
            true,
            matching_uuid_reader("local-uuid", Arc::clone(&reads)),
        )
        .await;
        let node = client.get_node("node-a").await.unwrap();
        assert_eq!(node.metadata.name.as_deref(), Some("node-a"));
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn get_node_does_not_read_local_uuid_when_validation_is_disabled() {
        let mut server = mockito::Server::new_async().await;
        let mock = server
            .mock("GET", "/api/v1/nodes/node-a")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(fake_node_json("wrong-uuid"))
            .create_async()
            .await;

        let reads = Arc::new(AtomicUsize::new(0));
        let (client, _temp_dir) = client_for_server(
            &server.url(),
            false,
            matching_uuid_reader("local-uuid", Arc::clone(&reads)),
        )
        .await;
        client.get_node("node-a").await.unwrap();
        assert_eq!(reads.load(Ordering::SeqCst), 0);
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn watch_node_checks_each_delivered_node_with_a_fresh_local_uuid() {
        let mut server = mockito::Server::new_async().await;
        let list_mock = server
            .mock("GET", "/api/v1/nodes")
            .match_query(mockito::Matcher::Regex("(^|&)limit=500(&|$)".to_string()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(fake_node_list_json("uuid-a"))
            .create_async()
            .await;
        let watch_body = format!(
            "{}{}",
            fake_watch_event("MODIFIED", "uuid-b"),
            fake_watch_event("MODIFIED", "uuid-c")
        );
        let watch_mock = server
            .mock("GET", "/api/v1/nodes")
            .match_query(mockito::Matcher::Regex("(^|&)watch=true(&|$)".to_string()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(watch_body)
            .create_async()
            .await;

        let reads = Arc::new(AtomicUsize::new(0));
        let reader = sequenced_uuid_reader(
            vec![
                Ok(OsUuid::from("uuid-a")),
                Ok(OsUuid::from("uuid-b")),
                Ok(OsUuid::from("uuid-b")),
            ],
            Arc::clone(&reads),
        );
        let (client, _temp_dir) = client_for_server(&server.url(), true, reader).await;
        let mut stream = client.watch_node("node-a".to_string());

        let initial = timeout(TEST_TIMEOUT, stream.next())
            .await
            .expect("watch initial list timed out")
            .unwrap()
            .unwrap();
        assert_eq!(initial.metadata.name.as_deref(), Some("node-a"));
        let first_event = timeout(TEST_TIMEOUT, stream.next())
            .await
            .expect("first watch event timed out")
            .unwrap()
            .unwrap();
        assert_eq!(
            first_event.status.unwrap().node_info.unwrap().system_uuid,
            "uuid-b"
        );
        let second_event = timeout(TEST_TIMEOUT, stream.next())
            .await
            .expect("second watch event timed out")
            .unwrap()
            .unwrap_err();
        assert!(matches!(second_event, K8sClientError::NodeGone));
        assert_eq!(reads.load(Ordering::SeqCst), 3);
        list_mock.assert_async().await;
        watch_mock.assert_async().await;
    }

    #[tokio::test]
    async fn watch_node_bypasses_uuid_reads_when_validation_is_disabled() {
        let mut server = mockito::Server::new_async().await;
        let list_mock = server
            .mock("GET", "/api/v1/nodes")
            .match_query(mockito::Matcher::Regex("(^|&)limit=500(&|$)".to_string()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(fake_node_list_json("uuid-a"))
            .create_async()
            .await;
        let watch_mock = server
            .mock("GET", "/api/v1/nodes")
            .match_query(mockito::Matcher::Regex("(^|&)watch=true(&|$)".to_string()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(fake_watch_event("MODIFIED", "different-uuid"))
            .create_async()
            .await;

        let reads = Arc::new(AtomicUsize::new(0));
        let (client, _temp_dir) = client_for_server(
            &server.url(),
            false,
            matching_uuid_reader("uuid-a", Arc::clone(&reads)),
        )
        .await;
        let mut stream = client.watch_node("node-a".to_string());
        for _ in 0..2 {
            let node = timeout(TEST_TIMEOUT, stream.next())
                .await
                .expect("watch node timed out")
                .unwrap()
                .unwrap();
            assert_eq!(node.metadata.name.as_deref(), Some("node-a"));
        }
        assert_eq!(reads.load(Ordering::SeqCst), 0);
        list_mock.assert_async().await;
        watch_mock.assert_async().await;
    }
}
