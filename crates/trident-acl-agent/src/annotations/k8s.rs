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

use osutils::machine_id;
use sysdefs::osuuid::OsUuid;

use crate::core::config::KubernetesConfig;

type UuidReader = Arc<dyn Fn() -> Result<OsUuid, Error> + Send + Sync>;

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
    read_uuid: UuidReader,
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
            read_uuid: Arc::new(machine_id::product_uuid),
        })
    }

    pub fn cluster_url(&self) -> &str {
        &self.cluster_url
    }

    pub async fn get_node(&self, name: &str) -> Result<Node, K8sClientError> {
        let node = self.api.get(name).await.map_err(map_kube_error)?;
        if self.validate_node_uuid {
            verify_node_identity(&node, name, (self.read_uuid)())?;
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
        let read_uuid = Arc::clone(&self.read_uuid);
        watcher::watcher(self.api.clone(), watcher_config)
            .default_backoff()
            .touched_objects()
            .map_err(map_watch_error)
            .and_then(move |node| {
                let result = if validate_node_uuid {
                    verify_node_identity(&node, &name, read_uuid())
                } else {
                    Ok(())
                };
                async move { result.map(|()| node) }
            })
            .boxed()
    }
}

fn verify_node_identity(
    node: &Node,
    name: &str,
    local_uuid: Result<OsUuid, Error>,
) -> Result<(), K8sClientError> {
    let local_uuid = match local_uuid {
        Ok(uuid) => uuid.to_string(),
        Err(err) => {
            warn!("could not read local product UUID for node {name}; skipping identity verification: {err:#}");
            return Ok(());
        }
    };
    if local_uuid.trim().is_empty() {
        return Ok(());
    }
    let Some(node_info) = node
        .status
        .as_ref()
        .and_then(|status| status.node_info.as_ref())
    else {
        return Ok(());
    };
    if node_info.system_uuid.is_empty() {
        return Ok(());
    }
    if !local_uuid.eq_ignore_ascii_case(&node_info.system_uuid) {
        warn!("system UUID for node {name} does not match local product UUID");
        return Err(K8sClientError::NodeGone);
    }
    Ok(())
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

    use anyhow::anyhow;
    use k8s_openapi::api::core::v1::{NodeStatus, NodeSystemInfo};
    use mockito::{Matcher, Server};
    use tokio::time;

    use crate::core::config::KubernetesConfig;

    fn node_with_uuid(uuid: &str) -> Node {
        Node {
            metadata: kube::api::ObjectMeta {
                name: Some("test-node".to_string()),
                resource_version: Some("1".to_string()),
                ..Default::default()
            },
            status: Some(NodeStatus {
                node_info: Some(NodeSystemInfo {
                    system_uuid: uuid.to_string(),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn test_client(url: &str, validate_node_uuid: bool, read_uuid: UuidReader) -> NodeClient {
        let client = Client::try_from(Config::new(url.parse().unwrap())).unwrap();
        NodeClient {
            api: Api::all(client),
            poll_interval: Duration::from_secs(2),
            cluster_url: url.to_string(),
            validate_node_uuid,
            read_uuid,
        }
    }

    #[test]
    fn identity_skips_unavailable_local_uuid() {
        verify_node_identity(
            &node_with_uuid("remote"),
            "test-node",
            Err(anyhow!("unavailable")),
        )
        .unwrap();
    }

    #[test]
    fn identity_skips_empty_and_whitespace_local_uuid() {
        for uuid in ["", " \t\n"] {
            verify_node_identity(&node_with_uuid("remote"), "test-node", Ok(uuid.into())).unwrap();
        }
    }

    #[test]
    fn identity_skips_absent_node_status() {
        verify_node_identity(&Node::default(), "test-node", Ok("local".into())).unwrap();
    }

    #[test]
    fn identity_skips_absent_node_info() {
        let node = Node {
            status: Some(NodeStatus::default()),
            ..Default::default()
        };
        verify_node_identity(&node, "test-node", Ok("local".into())).unwrap();
    }

    #[test]
    fn identity_skips_empty_remote_uuid() {
        verify_node_identity(&node_with_uuid(""), "test-node", Ok("local".into())).unwrap();
    }

    #[test]
    fn identity_accepts_exact_uuid() {
        verify_node_identity(
            &node_with_uuid("example-id"),
            "test-node",
            Ok("example-id".into()),
        )
        .unwrap();
    }

    #[test]
    fn identity_accepts_ascii_case_differences() {
        verify_node_identity(
            &node_with_uuid("Example-ID"),
            "test-node",
            Ok("eXAMPLE-id".into()),
        )
        .unwrap();
    }

    #[test]
    fn identity_rejects_mismatch() {
        let err = verify_node_identity(&node_with_uuid("remote"), "test-node", Ok("local".into()))
            .unwrap_err();
        assert!(matches!(err, K8sClientError::NodeGone));
    }

    #[tokio::test]
    async fn public_get_node_checks_each_response_only_when_enabled() {
        let mut server = Server::new_async().await;
        let expected = node_with_uuid("remote");
        let mock = server
            .mock("GET", "/api/v1/nodes/test-node")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(serde_json::to_string(&expected).unwrap())
            .expect(3)
            .create_async()
            .await;
        let calls = Arc::new(AtomicUsize::new(0));
        let reader_calls = Arc::clone(&calls);
        let reader = move || {
            let uuid = if reader_calls.fetch_add(1, Ordering::SeqCst) == 0 {
                "remote"
            } else {
                "different"
            };
            Ok(uuid.into())
        };
        let client = test_client(&server.url(), true, Arc::new(reader));

        assert_eq!(client.get_node("test-node").await.unwrap(), expected);
        let err = client.get_node("test-node").await.unwrap_err();
        assert!(matches!(err, K8sClientError::NodeGone));
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        let client = test_client(
            &server.url(),
            false,
            Arc::new(|| panic!("disabled reader called")),
        );
        assert_eq!(client.get_node("test-node").await.unwrap(), expected);
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn new_propagates_node_uuid_validation_config() {
        let server = Server::new_async().await;
        let tempdir = tempfile::tempdir().unwrap();
        let kubeconfig_path = tempdir.path().join("kubeconfig");
        std::fs::write(
            &kubeconfig_path,
            format!(
                "apiVersion: v1\nkind: Config\nclusters:\n- name: test\n  cluster:\n    server: {}\ncontexts:\n- name: test\n  context:\n    cluster: test\n    user: test\ncurrent-context: test\nusers:\n- name: test\n  user: {{}}\n",
                server.url()
            ),
        )
        .unwrap();

        for enabled in [false, true] {
            let config = KubernetesConfig {
                kubeconfig: kubeconfig_path.clone(),
                validate_node_uuid: enabled,
                ..Default::default()
            };
            let client = NodeClient::new(&config).await.unwrap();
            assert_eq!(client.validate_node_uuid, enabled);
        }
    }

    async fn watch_results(validate: bool) {
        let mut server = Server::new_async().await;
        let nodes = [
            node_with_uuid("first"),
            node_with_uuid("second"),
            node_with_uuid("third"),
        ];
        let list = server
            .mock("GET", "/api/v1/nodes")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("fieldSelector".into(), "metadata.name=test-node".into()),
                Matcher::UrlEncoded("limit".into(), "500".into()),
            ]))
            .with_header("content-type", "application/json")
            .with_body(json!({"apiVersion":"v1", "kind":"NodeList", "metadata":{"resourceVersion":"1"}, "items":[]}).to_string())
            .expect(1)
            .create_async()
            .await;
        let events = nodes
            .iter()
            .map(|node| json!({"type": "MODIFIED", "object": node}).to_string() + "\n")
            .collect::<String>();
        let watch = server
            .mock("GET", "/api/v1/nodes")
            .match_query(Matcher::UrlEncoded("watch".into(), "true".into()))
            .with_header("content-type", "application/json")
            .with_body(events)
            .expect(1)
            .create_async()
            .await;
        let calls = Arc::new(AtomicUsize::new(0));
        let client = test_client(
            &server.url(),
            validate,
            Arc::new({
                let reader_calls = Arc::clone(&calls);
                move || {
                    let index = reader_calls.fetch_add(1, Ordering::SeqCst);
                    Ok(["first", "second", "different"][index].into())
                }
            }),
        );
        let mut stream = client.watch_node("test-node".into());

        for (index, expected) in nodes.iter().enumerate() {
            let result = time::timeout(Duration::from_secs(5), stream.next())
                .await
                .expect("watch event timed out")
                .expect("watch ended unexpectedly");
            if validate && index == 2 {
                assert!(matches!(result, Err(K8sClientError::NodeGone)));
            } else {
                assert_eq!(result.unwrap(), *expected);
            }
        }
        assert_eq!(calls.load(Ordering::SeqCst), if validate { 3 } else { 0 });
        list.assert_async().await;
        watch.assert_async().await;
    }

    #[tokio::test]
    async fn watch_checks_each_event_with_fresh_uuid() {
        watch_results(true).await;
    }

    #[tokio::test]
    async fn watch_does_not_read_uuid_when_disabled() {
        watch_results(false).await;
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
