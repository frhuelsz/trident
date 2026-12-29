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

use std::{collections::BTreeMap, time::Duration};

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

use osutils::osuuid;
use sysdefs::osuuid::OsUuid;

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
    #[cfg(test)]
    local_uuid_reader: Option<std::sync::Arc<dyn Fn() -> Result<OsUuid, Error> + Send + Sync>>,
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
            #[cfg(test)]
            local_uuid_reader: None,
        })
    }

    pub fn cluster_url(&self) -> &str {
        &self.cluster_url
    }

    pub async fn get_node(&self, name: &str) -> Result<Node, K8sClientError> {
        let node = self.api.get(name).await.map_err(map_kube_error)?;
        if self.validate_node_uuid {
            verify_node_identity(&node, name, self.read_local_uuid())?;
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
        #[cfg(test)]
        let local_uuid_reader = self.local_uuid_reader.clone();
        watcher::watcher(self.api.clone(), watcher_config)
            .default_backoff()
            .touched_objects()
            .map_err(map_watch_error)
            .and_then(move |node| {
                let result = if validate_node_uuid {
                    let local_uuid = {
                        #[cfg(test)]
                        if let Some(reader) = &local_uuid_reader {
                            reader()
                        } else {
                            osuuid::read_product_uuid()
                        }
                        #[cfg(not(test))]
                        {
                            osuuid::read_product_uuid()
                        }
                    };
                    verify_node_identity(&node, &name, local_uuid)
                } else {
                    Ok(())
                };
                futures::future::ready(result.map(|()| node))
            })
            .boxed()
    }

    fn read_local_uuid(&self) -> Result<OsUuid, Error> {
        #[cfg(test)]
        if let Some(reader) = &self.local_uuid_reader {
            return reader();
        }

        osuuid::read_product_uuid()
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
            warn!("Unable to read local system UUID for node {name}: {error:#}");
            return Ok(());
        }
    };
    if local_uuid.trim().is_empty() {
        warn!("Local system UUID is empty; skipping identity check for node {name}");
        return Ok(());
    }

    let Some(node_uuid) = node
        .status
        .as_ref()
        .and_then(|status| status.node_info.as_ref())
        .map(|node_info| node_info.system_uuid.as_str())
        .filter(|node_uuid| !node_uuid.is_empty())
    else {
        warn!("Node {name} has no system UUID; skipping identity check");
        return Ok(());
    };

    if !local_uuid.eq_ignore_ascii_case(node_uuid) {
        warn!("Node {name} system UUID does not match the local system UUID");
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

    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    use mockito::{Matcher, Server};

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

    fn node_with_uuid(system_uuid: &str) -> Node {
        serde_json::from_value(json!({
            "metadata": {"name": "node-a"},
            "status": {"nodeInfo": {"systemUUID": system_uuid}}
        }))
        .expect("valid Node")
    }

    #[test]
    fn verify_node_identity_skips_unavailable_identity_values() {
        let mut missing_status: Node = serde_json::from_value(json!({
            "metadata": {"name": "node-a"}
        }))
        .expect("valid Node without status");
        let missing_node_info = node_with_uuid("");
        let empty_node_uuid = node_with_uuid("");
        // A missing nodeInfo is distinct from an empty systemUUID.
        let mut missing_node_info = missing_node_info;
        missing_node_info.status.as_mut().unwrap().node_info = None;
        missing_status.status = None;

        for result in [
            verify_node_identity(
                &node_with_uuid("abc"),
                "node-a",
                Err(Error::msg("unavailable")),
            ),
            verify_node_identity(&node_with_uuid("abc"), "node-a", Ok(OsUuid::from(""))),
            verify_node_identity(&node_with_uuid("abc"), "node-a", Ok(OsUuid::from(" \t\n"))),
            verify_node_identity(&missing_status, "node-a", Ok(OsUuid::from("abc"))),
            verify_node_identity(&missing_node_info, "node-a", Ok(OsUuid::from("abc"))),
            verify_node_identity(&empty_node_uuid, "node-a", Ok(OsUuid::from("abc"))),
        ] {
            assert!(result.is_ok());
        }
    }

    #[test]
    fn verify_node_identity_compares_untrimmed_strings_ignoring_ascii_case() {
        assert!(
            verify_node_identity(&node_with_uuid("AbC"), "node-a", Ok(OsUuid::from("aBc"))).is_ok()
        );
        assert!(matches!(
            verify_node_identity(&node_with_uuid(" \t"), "node-a", Ok(OsUuid::from("abc"))),
            Err(K8sClientError::NodeGone)
        ));

        for (local, node) in [
            ("abc", " abc"),
            ("abc", "abc "),
            (" abc", "abc"),
            ("abc ", "abc"),
        ] {
            assert!(matches!(
                verify_node_identity(&node_with_uuid(node), "node-a", Ok(OsUuid::from(local))),
                Err(K8sClientError::NodeGone)
            ));
        }
    }

    fn test_node_client(
        server_url: &str,
        validate_node_uuid: bool,
        reader: Arc<dyn Fn() -> Result<OsUuid, Error> + Send + Sync>,
    ) -> NodeClient {
        let client_config = Config::new(server_url.parse().expect("valid mock URL"));
        let client = Client::try_from(client_config).expect("build mock Kubernetes client");
        NodeClient {
            api: Api::all(client),
            poll_interval: Duration::from_secs(1),
            cluster_url: server_url.to_string(),
            validate_node_uuid,
            local_uuid_reader: Some(reader),
        }
    }

    fn node_reader(
        value: &'static str,
        calls: Arc<AtomicUsize>,
    ) -> Arc<dyn Fn() -> Result<OsUuid, Error> + Send + Sync> {
        Arc::new(move || {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(OsUuid::from(value))
        })
    }

    #[tokio::test]
    async fn get_node_checks_identity_only_when_enabled() {
        let mut server = Server::new_async().await;
        let response = serde_json::to_string(&node_with_uuid("different")).unwrap();
        let mock = server
            .mock("GET", "/api/v1/nodes/node-a")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(response)
            .expect(2)
            .create_async()
            .await;

        let disabled_calls = Arc::new(AtomicUsize::new(0));
        let disabled = test_node_client(
            &server.url(),
            false,
            node_reader("local", disabled_calls.clone()),
        );
        let node = disabled
            .get_node("node-a")
            .await
            .expect("disabled GET should pass through the API Node");
        assert_eq!(node.metadata.name.as_deref(), Some("node-a"));
        assert_eq!(
            node.status
                .as_ref()
                .and_then(|status| status.node_info.as_ref())
                .map(|node_info| node_info.system_uuid.as_str()),
            Some("different")
        );
        assert_eq!(disabled_calls.load(Ordering::SeqCst), 0);

        let enabled_calls = Arc::new(AtomicUsize::new(0));
        let enabled = test_node_client(
            &server.url(),
            true,
            node_reader("local", enabled_calls.clone()),
        );
        assert!(matches!(
            enabled.get_node("node-a").await,
            Err(K8sClientError::NodeGone)
        ));
        assert_eq!(enabled_calls.load(Ordering::SeqCst), 1);
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn watch_node_checks_each_delivered_node_only_when_enabled() {
        let mut server = Server::new_async().await;
        let list_body = json!({
            "apiVersion": "v1",
            "kind": "NodeList",
            "metadata": {"resourceVersion": "1"},
            "items": [
                node_with_uuid("local"),
                node_with_uuid("different")
            ]
        })
        .to_string();
        let mock = server
            .mock("GET", "/api/v1/nodes")
            .match_query(Matcher::Any)
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(list_body)
            .expect(2)
            .create_async()
            .await;

        let disabled_calls = Arc::new(AtomicUsize::new(0));
        let disabled = test_node_client(
            &server.url(),
            false,
            node_reader("local", disabled_calls.clone()),
        );
        let mut disabled_stream = disabled.watch_node("node-a".to_string());
        let first = disabled_stream.next().await.unwrap().expect("first Node");
        assert_eq!(first.metadata.name.as_deref(), Some("node-a"));
        assert_eq!(
            first
                .status
                .as_ref()
                .and_then(|status| status.node_info.as_ref())
                .map(|node_info| node_info.system_uuid.as_str()),
            Some("local")
        );
        let second = disabled_stream.next().await.unwrap().expect("second Node");
        assert_eq!(second.metadata.name.as_deref(), Some("node-a"));
        assert_eq!(
            second
                .status
                .as_ref()
                .and_then(|status| status.node_info.as_ref())
                .map(|node_info| node_info.system_uuid.as_str()),
            Some("different")
        );
        assert_eq!(disabled_calls.load(Ordering::SeqCst), 0);
        drop(disabled_stream);

        let enabled_calls = Arc::new(AtomicUsize::new(0));
        let enabled = test_node_client(
            &server.url(),
            true,
            node_reader("local", enabled_calls.clone()),
        );
        let mut enabled_stream = enabled.watch_node("node-a".to_string());
        let first = enabled_stream.next().await.unwrap();
        assert!(first.is_ok(), "{first:?}");
        assert!(matches!(
            enabled_stream.next().await.unwrap(),
            Err(K8sClientError::NodeGone)
        ));
        assert_eq!(enabled_calls.load(Ordering::SeqCst), 2);
        mock.assert_async().await;
    }
}
