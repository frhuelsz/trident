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

use osutils::product_uuid;
use sysdefs::osuuid::OsUuid;
use thiserror::Error;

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
            uuid_reader: Arc::new(product_uuid::read),
        })
    }

    pub fn cluster_url(&self) -> &str {
        &self.cluster_url
    }

    pub async fn get_node(&self, name: &str) -> Result<Node, K8sClientError> {
        map_get_result(
            self.api.get(name).await.map_err(map_kube_error),
            name,
            self.validate_node_uuid,
            &*self.uuid_reader,
        )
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
            .map(move |item| map_watch_item(item, &name, validate_node_uuid, &*uuid_reader))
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
        Err(err) => {
            warn!("Could not read local product UUID for node {name}: {err:#}");
            return Ok(());
        }
    };
    if local_uuid.trim().is_empty() {
        return Ok(());
    }
    let Some(remote_uuid) = node
        .status
        .as_ref()
        .and_then(|status| status.node_info.as_ref())
        .map(|info| info.system_uuid.as_str())
        .filter(|uuid| !uuid.is_empty())
    else {
        return Ok(());
    };
    if !local_uuid.eq_ignore_ascii_case(remote_uuid) {
        warn!("System UUID mismatch for node {name}");
        return Err(K8sClientError::NodeGone);
    }
    Ok(())
}

fn map_get_result(
    result: Result<Node, K8sClientError>,
    name: &str,
    enabled: bool,
    reader: &dyn Fn() -> Result<OsUuid, Error>,
) -> Result<Node, K8sClientError> {
    result.and_then(|node| {
        if enabled {
            verify_node_identity(&node, name, reader())?;
        }
        Ok(node)
    })
}

fn map_watch_item(
    item: Result<Node, K8sClientError>,
    name: &str,
    enabled: bool,
    reader: &dyn Fn() -> Result<OsUuid, Error>,
) -> Result<Node, K8sClientError> {
    item.and_then(|node| {
        if enabled {
            verify_node_identity(&node, name, reader())?;
        }
        Ok(node)
    })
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
        env,
        process::Command,
        sync::{
            atomic::{AtomicUsize, Ordering},
            Mutex,
        },
    };

    use anyhow::anyhow;
    use k8s_openapi::api::core::v1::{NodeStatus, NodeSystemInfo};
    use log::{Level, LevelFilter, Log, Metadata, Record};
    use mockito::{Matcher, Server};
    use tokio::time;

    fn node(uuid: &str) -> Node {
        Node {
            metadata: kube::api::ObjectMeta {
                name: Some("node-a".into()),
                resource_version: Some("1".into()),
                ..Default::default()
            },
            status: Some(NodeStatus {
                node_info: Some(NodeSystemInfo {
                    system_uuid: uuid.into(),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn verifies_node_identity_and_skips_missing_data() {
        let valid = node("1234-ABCD");
        assert!(verify_node_identity(&valid, "node-a", Err(anyhow!("unavailable"))).is_ok());
        assert!(verify_node_identity(&valid, "node-a", Ok(OsUuid::from(" \t "))).is_ok());
        assert!(verify_node_identity(&Node::default(), "node-a", Ok(OsUuid::from("x"))).is_ok());
        let no_info = Node {
            status: Some(NodeStatus::default()),
            ..Default::default()
        };
        assert!(verify_node_identity(&no_info, "node-a", Ok(OsUuid::from("x"))).is_ok());
        assert!(verify_node_identity(&node(""), "node-a", Ok(OsUuid::from("x"))).is_ok());
        assert!(verify_node_identity(&valid, "node-a", Ok(OsUuid::from("1234-ABCD"))).is_ok());
        assert!(verify_node_identity(&valid, "node-a", Ok(OsUuid::from("1234-abcd"))).is_ok());
        assert!(verify_node_identity(
            &node("A0A0A0A0-A0A0-A0A0-A0A0-A0A0A0A0A0A0"),
            "node-a",
            Ok(OsUuid::from("a0a0a0a0-a0a0-a0a0-a0a0-a0a0a0a0a0a0"))
        )
        .is_ok());
        assert!(matches!(
            verify_node_identity(&valid, "node-a", Ok(OsUuid::from("different"))),
            Err(K8sClientError::NodeGone)
        ));
        assert!(matches!(
            verify_node_identity(&node("1234"), "node-a", Ok(OsUuid::from(" 1234 "))),
            Err(K8sClientError::NodeGone)
        ));
    }

    // Install a logger only in a dedicated subprocess, so parallel tests and
    // any other logger initialization in the test binary cannot interfere.
    #[test]
    fn identity_warnings_are_logged() {
        const CHILD_ENV: &str = "TRIDENT_TEST_IDENTITY_WARNING_CHILD";
        if env::var_os(CHILD_ENV).is_none() {
            let output = Command::new(env::current_exe().unwrap())
                .args([
                    "--exact",
                    "annotations::k8s::tests::identity_warnings_are_logged",
                    "--nocapture",
                ])
                .env(CHILD_ENV, "1")
                .output()
                .expect("run isolated logging test");
            assert!(
                output.status.success(),
                "isolated logging test failed:\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        struct CaptureLogger(Mutex<Vec<(Level, String)>>);
        impl Log for CaptureLogger {
            fn enabled(&self, _: &Metadata<'_>) -> bool {
                true
            }

            fn log(&self, record: &Record<'_>) {
                self.0
                    .lock()
                    .unwrap()
                    .push((record.level(), record.args().to_string()));
            }

            fn flush(&self) {}
        }
        static LOGGER: CaptureLogger = CaptureLogger(Mutex::new(Vec::new()));
        log::set_logger(&LOGGER).expect("install isolated logger");
        log::set_max_level(LevelFilter::Warn);

        let error = anyhow!("permission denied").context("reading DMI fixture");
        assert!(verify_node_identity(&node("remote"), "read-node", Err(error)).is_ok());
        assert!(matches!(
            verify_node_identity(&node("remote"), "mismatch-node", Ok(OsUuid::from("local"))),
            Err(K8sClientError::NodeGone)
        ));

        let records = LOGGER.0.lock().unwrap();
        assert!(
            records.iter().any(|(level, message)| *level == Level::Warn
                && message.contains("read-node")
                && message.contains("reading DMI fixture")
                && message.contains("permission denied")),
            "missing read warning: {records:?}"
        );
        assert!(
            records.iter().any(|(level, message)| *level == Level::Warn
                && message.contains("mismatch-node")
                && message.contains("mismatch")),
            "missing mismatch warning: {records:?}"
        );
    }

    fn mock_client(
        server: &Server,
        enabled: bool,
        values: Vec<&'static str>,
    ) -> (NodeClient, Arc<AtomicUsize>) {
        let config = Config::new(server.url().parse().expect("server URL"));
        let client = Client::try_from(config).expect("mock kube client");
        let calls = Arc::new(AtomicUsize::new(0));
        let reader_calls = Arc::clone(&calls);
        let values = Mutex::new(VecDeque::from(values));
        let uuid_reader = Arc::new(move || {
            reader_calls.fetch_add(1, Ordering::SeqCst);
            Ok(OsUuid::from(
                values.lock().unwrap().pop_front().expect("unexpected read"),
            ))
        });
        (
            NodeClient {
                api: Api::all(client),
                poll_interval: Duration::from_secs(1),
                cluster_url: server.url(),
                validate_node_uuid: enabled,
                uuid_reader,
            },
            calls,
        )
    }

    #[tokio::test]
    async fn get_node_validates_identity() {
        let mut server = Server::new_async().await;
        let response = serde_json::to_string(&node("remote")).unwrap();
        let mock = server
            .mock("GET", "/api/v1/nodes/node-a")
            .with_header("content-type", "application/json")
            .with_body(response)
            .expect(3)
            .create_async()
            .await;

        let (client, calls) = mock_client(&server, true, vec!["different"]);
        assert!(matches!(
            client.get_node("node-a").await,
            Err(K8sClientError::NodeGone)
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let (client, calls) = mock_client(&server, true, vec!["remote"]);
        assert_eq!(client.get_node("node-a").await.unwrap(), node("remote"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let (client, calls) = mock_client(&server, false, vec!["different"]);
        assert_eq!(client.get_node("node-a").await.unwrap(), node("remote"));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn get_node_error_does_not_read_uuid() {
        let mut server = Server::new_async().await;
        let mock = server
            .mock("GET", "/api/v1/nodes/node-a")
            .with_status(403)
            .with_header("content-type", "application/json")
            .with_body(serde_json::to_string(&error_response(403)).unwrap())
            .create_async()
            .await;
        let (client, calls) = mock_client(&server, true, vec![]);
        assert!(matches!(
            client.get_node("node-a").await,
            Err(K8sClientError::Api(_))
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn watch_node_validates_each_event() {
        let mut server = Server::new_async().await;
        let list = server
            .mock("GET", "/api/v1/nodes")
            .match_query(Matcher::UrlEncoded("limit".into(), "500".into()))
            .with_header("content-type", "application/json")
            .with_body(r#"{"apiVersion":"v1","kind":"NodeList","metadata":{"resourceVersion":"1"},"items":[]}"#)
            .expect(2)
            .create_async()
            .await;
        let body = [
            json!({"type": "ADDED", "object": node("first")}),
            json!({"type": "MODIFIED", "object": node("second")}),
            json!({"type": "MODIFIED", "object": node("third")}),
            json!({"type": "ERROR", "object": error_response(403)}),
        ]
        .iter()
        .map(|event| format!("{event}\n"))
        .collect::<String>();
        let watch = server
            .mock("GET", "/api/v1/nodes")
            .match_query(Matcher::UrlEncoded("watch".into(), "true".into()))
            .with_header("content-type", "application/json")
            .with_body(body)
            .expect(2)
            .create_async()
            .await;

        let (client, calls) = mock_client(&server, true, vec!["first", "second", "different"]);
        let mut stream = client.watch_node("node-a".into());
        let first = time::timeout(Duration::from_secs(5), stream.next())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first.unwrap(), node("first"));
        let second = time::timeout(Duration::from_secs(5), stream.next())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second.unwrap(), node("second"));
        let third = time::timeout(Duration::from_secs(5), stream.next())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(third, Err(K8sClientError::NodeGone)));
        let error = time::timeout(Duration::from_secs(5), stream.next())
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(error, Err(K8sClientError::Watch(WatchError::WatchError(ref e))) if e.code == 403)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 3);

        let (client, calls) = mock_client(&server, false, vec!["different"]);
        let mut stream = client.watch_node("node-a".into());
        let first = time::timeout(Duration::from_secs(5), stream.next())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first.unwrap(), node("first"));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        list.assert_async().await;
        watch.assert_async().await;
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
