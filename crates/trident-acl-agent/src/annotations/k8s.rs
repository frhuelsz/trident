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
use thiserror::Error;

use osutils::dmi;
use sysdefs::osuuid::OsUuid;

use crate::core::config::KubernetesConfig;

/// Floor for the Kubernetes watch request's `timeoutSeconds`, decoupled from
/// `poll_interval` (see [`NodeClient::watch_node`]). Sits comfortably under
/// typical apiserver request-timeout defaults (~300s) while avoiding
/// reconnect churn on an otherwise-healthy watch.
const WATCH_TIMEOUT_SECS: u32 = 290;

type UuidReader = Arc<dyn Fn() -> Result<OsUuid, Error> + Send + Sync>;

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
    uuid_reader: UuidReader,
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
            uuid_reader: Arc::new(dmi::get_product_uuid),
        })
    }

    pub fn cluster_url(&self) -> &str {
        &self.cluster_url
    }

    pub async fn get_node(&self, name: &str) -> Result<Node, K8sClientError> {
        let node = self.api.get(name).await.map_err(map_kube_error)?;
        verify_get_result(node, name, self.validate_node_uuid, || (self.uuid_reader)())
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
        let read_uuid = self.uuid_reader.clone();
        watcher::watcher(self.api.clone(), watcher_config)
            .default_backoff()
            .touched_objects()
            .map_err(map_watch_error)
            .and_then(move |node| {
                futures::future::ready(verify_watch_result(node, &name, validate_node_uuid, || {
                    read_uuid()
                }))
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
        Ok(uuid) => uuid.to_string(),
        Err(error) => {
            warn!("Could not read local product UUID for Node '{name}'; skipping identity validation: {error:#}");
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
        .filter(|node_uuid| !node_uuid.is_empty())
    else {
        return Ok(());
    };

    if node_uuid.eq_ignore_ascii_case(&local_uuid) {
        Ok(())
    } else {
        warn!(
            "Kubernetes Node '{name}' systemUUID does not match local product UUID; treating Node as gone"
        );
        Err(K8sClientError::NodeGone)
    }
}

fn verify_get_result<F>(
    node: Node,
    name: &str,
    enabled: bool,
    read_uuid: F,
) -> Result<Node, K8sClientError>
where
    F: FnOnce() -> Result<OsUuid, Error>,
{
    verify_node_if_enabled(&node, name, enabled, read_uuid)?;
    Ok(node)
}

fn verify_watch_result<F>(
    node: Node,
    name: &str,
    enabled: bool,
    read_uuid: F,
) -> Result<Node, K8sClientError>
where
    F: FnOnce() -> Result<OsUuid, Error>,
{
    verify_node_if_enabled(&node, name, enabled, read_uuid)?;
    Ok(node)
}

fn verify_node_if_enabled<F>(
    node: &Node,
    name: &str,
    enabled: bool,
    read_uuid: F,
) -> Result<(), K8sClientError>
where
    F: FnOnce() -> Result<OsUuid, Error>,
{
    if enabled {
        verify_node_identity(node, name, read_uuid())
    } else {
        Ok(())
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

    use std::sync::atomic::{AtomicUsize, Ordering};

    use mockito::Server;

    fn node_with_uuid(system_uuid: &str) -> Node {
        serde_json::from_value(json!({"status": {"nodeInfo": {"systemUUID": system_uuid}}}))
            .unwrap()
    }

    fn local_uuid(value: &str) -> OsUuid {
        OsUuid::from(value)
    }

    fn test_client(server_url: &str, enabled: bool, uuid_reader: UuidReader) -> NodeClient {
        let client_config = Config::new(server_url.parse().unwrap());
        let client = Client::try_from(client_config).unwrap();
        NodeClient {
            api: Api::all(client),
            poll_interval: Duration::from_secs(290),
            cluster_url: server_url.to_string(),
            validate_node_uuid: enabled,
            uuid_reader,
        }
    }

    fn node_value(system_uuid: &str) -> serde_json::Value {
        json!({
            "apiVersion": "v1",
            "kind": "Node",
            "metadata": {"name": "node-a", "resourceVersion": "1"},
            "status": {"nodeInfo": {"systemUUID": system_uuid}}
        })
    }

    #[test]
    fn node_identity_skips_unavailable_or_empty_values() {
        let node = node_with_uuid("different");
        assert!(verify_node_identity(&node, "node-a", Err(Error::msg("unavailable"))).is_ok());
        assert!(verify_node_identity(&node, "node-a", Ok(local_uuid(" \t "))).is_ok());
        assert!(verify_node_identity(&Node::default(), "node-a", Ok(local_uuid("local"))).is_ok());

        let mut no_node_info = node.clone();
        no_node_info.status = Some(Default::default());
        assert!(verify_node_identity(&no_node_info, "node-a", Ok(local_uuid("local"))).is_ok());

        assert!(
            verify_node_identity(&node_with_uuid(""), "node-a", Ok(local_uuid("local"))).is_ok()
        );
    }

    #[test]
    fn node_identity_compares_ascii_case_insensitively_without_trimming_nonempty_local_uuid() {
        assert!(verify_node_identity(
            &node_with_uuid("1234-ABCD"),
            "node-a",
            Ok(local_uuid("1234-abcd"))
        )
        .is_ok());
        assert!(matches!(
            verify_node_identity(&node_with_uuid("ABC"), "node-a", Ok(local_uuid(" ABC "))),
            Err(K8sClientError::NodeGone)
        ));
        assert!(verify_node_identity(
            &node_with_uuid("1234-abcd"),
            "node-a",
            Ok(local_uuid("1234-ABCD"))
        )
        .is_ok());
    }

    #[test]
    fn node_identity_mismatch_and_node_whitespace_are_node_gone() {
        for node_uuid in ["other", "  ABC  ", "   "] {
            assert!(matches!(
                verify_node_identity(&node_with_uuid(node_uuid), "node-a", Ok(local_uuid("ABC"))),
                Err(K8sClientError::NodeGone)
            ));
        }
    }

    #[tokio::test]
    async fn get_node_method_uses_validation_and_reader_only_when_enabled() {
        let mut server = Server::new_async().await;
        let get_mock = server
            .mock("GET", "/api/v1/nodes/node-a")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(node_value("other").to_string())
            .expect(1)
            .create_async()
            .await;
        let reads = Arc::new(AtomicUsize::new(0));
        let read_count = reads.clone();
        let client = test_client(
            &server.url(),
            true,
            Arc::new(move || {
                read_count.fetch_add(1, Ordering::SeqCst);
                Ok(local_uuid("uuid"))
            }),
        );
        assert!(matches!(
            client.get_node("node-a").await,
            Err(K8sClientError::NodeGone)
        ));
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        get_mock.assert();

        let mut server = Server::new_async().await;
        let get_mock = server
            .mock("GET", "/api/v1/nodes/node-a")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(node_value("other").to_string())
            .expect(1)
            .create_async()
            .await;
        let reads = Arc::new(AtomicUsize::new(0));
        let read_count = reads.clone();
        let client = test_client(
            &server.url(),
            false,
            Arc::new(move || {
                read_count.fetch_add(1, Ordering::SeqCst);
                Ok(local_uuid("uuid"))
            }),
        );
        assert!(client.get_node("node-a").await.is_ok());
        assert_eq!(reads.load(Ordering::SeqCst), 0);
        get_mock.assert();
    }

    #[tokio::test]
    async fn watch_node_method_verifies_each_delivery_and_skips_when_disabled() {
        let mut server = Server::new_async().await;
        let list_mock = server
            .mock("GET", "/api/v1/nodes")
            .match_query(mockito::Matcher::Any)
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                json!({
                    "apiVersion": "v1",
                    "kind": "NodeList",
                    "metadata": {"resourceVersion": "1"},
                    "items": [node_value("UUID"), node_value("uuid")]
                })
                .to_string(),
            )
            .expect(1)
            .create_async()
            .await;
        let watch_mock = server
            .mock("GET", "/api/v1/nodes")
            .match_query(mockito::Matcher::Regex("watch".to_string()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(format!(
                "{{\"type\":\"ADDED\",\"object\":{}}}\n{{\"type\":\"MODIFIED\",\"object\":{}}}\n",
                node_value("UUID"),
                node_value("uuid")
            ))
            .expect(1)
            .create_async()
            .await;
        let reads = Arc::new(AtomicUsize::new(0));
        let read_count = reads.clone();
        let client = test_client(
            &server.url(),
            true,
            Arc::new(move || {
                read_count.fetch_add(1, Ordering::SeqCst);
                Ok(local_uuid("uUiD"))
            }),
        );
        let deliveries = client
            .watch_node("node-a".to_string())
            .take(3)
            .collect::<Vec<_>>()
            .await;
        assert_eq!(deliveries.len(), 3);
        assert!(
            deliveries.iter().all(|delivery| delivery.is_ok()),
            "{deliveries:?}"
        );
        assert_eq!(reads.load(Ordering::SeqCst), 3);
        list_mock.assert();
        watch_mock.assert();

        let mut server = Server::new_async().await;
        let list_mock = server
            .mock("GET", "/api/v1/nodes")
            .match_query(mockito::Matcher::Any)
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                json!({
                    "apiVersion": "v1",
                    "kind": "NodeList",
                    "metadata": {"resourceVersion": "1"},
                    "items": [node_value("other")]
                })
                .to_string(),
            )
            .expect(1)
            .create_async()
            .await;
        let reads = Arc::new(AtomicUsize::new(0));
        let read_count = reads.clone();
        let client = test_client(
            &server.url(),
            false,
            Arc::new(move || {
                read_count.fetch_add(1, Ordering::SeqCst);
                Ok(local_uuid("UUID"))
            }),
        );
        let deliveries = client
            .watch_node("node-a".to_string())
            .take(1)
            .collect::<Vec<_>>()
            .await;
        assert_eq!(deliveries.len(), 1);
        assert!(deliveries[0].is_ok());
        assert_eq!(reads.load(Ordering::SeqCst), 0);
        list_mock.assert();
    }

    #[tokio::test]
    async fn watch_node_method_reports_mismatching_watch_event_as_node_gone() {
        let mut server = Server::new_async().await;
        let list_mock = server
            .mock("GET", "/api/v1/nodes")
            .match_query(mockito::Matcher::Any)
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                json!({
                    "apiVersion": "v1",
                    "kind": "NodeList",
                    "metadata": {"resourceVersion": "1"},
                    "items": [node_value("UUID")]
                })
                .to_string(),
            )
            .expect(1)
            .create_async()
            .await;
        let watch_mock = server
            .mock("GET", "/api/v1/nodes")
            .match_query(mockito::Matcher::Regex("watch".to_string()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(format!(
                "{{\"type\":\"ADDED\",\"object\":{}}}\n",
                node_value("different")
            ))
            .expect(1)
            .create_async()
            .await;
        let reads = Arc::new(AtomicUsize::new(0));
        let read_count = reads.clone();
        let client = test_client(
            &server.url(),
            true,
            Arc::new(move || {
                read_count.fetch_add(1, Ordering::SeqCst);
                Ok(local_uuid("uuid"))
            }),
        );

        let deliveries = client
            .watch_node("node-a".to_string())
            .take(2)
            .collect::<Vec<_>>()
            .await;

        assert_eq!(deliveries.len(), 2);
        assert!(deliveries[0].is_ok());
        assert!(matches!(deliveries[1], Err(K8sClientError::NodeGone)));
        assert_eq!(reads.load(Ordering::SeqCst), 2);
        list_mock.assert();
        watch_mock.assert();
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
}
