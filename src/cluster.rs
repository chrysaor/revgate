//! The boundary to the Kubernetes API: the kubeconfig, the read requests, the one write of
//! `gate`, and the parsers that turn the ReplicaSets of a Deployment into domain values. Only
//! the `kubernetes` feature builds it.

use std::future::Future;
use std::num::NonZeroU64;
use std::time::{Duration, Instant};

use k8s_openapi::api::apps::v1::{Deployment, ReplicaSet};
use kube::api::{Api, ListParams, PostParams};
use kube::config::KubeConfigOptions;
use kube::core::Selector;
use kube::{Client, Config};

use crate::domain::{
    ClusterRevision, DeploymentName, Namespace, ReplicaSetState, Revision, Rollout,
};

/// The label that the Deployment controller puts on each of its ReplicaSets and their Pods.
const HASH_LABEL: &str = "pod-template-hash";
/// The annotation that numbers the revisions of a Deployment.
const REVISION_ANNOTATION: &str = "deployment.kubernetes.io/revision";

/// What `gate` writes to the Deployment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change<'a> {
    /// Set `spec.paused` to false.
    Resume,
    /// Set `spec.template` to the Pod template of the ReplicaSet of this revision, without its
    /// `pod-template-hash` label, and `spec.paused` to false, as `kubectl rollout undo` does.
    Undo(&'a Revision),
}

/// Where the Kubernetes API is: the kubeconfig context, or else the current context of the
/// kubeconfig, or else the service account of the Pod that runs revgate.
#[derive(Debug, Clone, Copy)]
pub struct Target<'a> {
    pub context: Option<&'a str>,
    pub namespace: &'a Namespace,
    pub deployment: &'a DeploymentName,
}

/// Reads the Deployment and the ReplicaSets it controls with two GET requests, and ends
/// within `timeout`.
pub fn read_rollout(target: Target<'_>, timeout: Duration) -> Result<Rollout, String> {
    block_on(timeout, async {
        let client = client(target.context).await?;
        let (found, listed) = read(&client, target).await?;
        rollout(&found, &listed)
    })
}

#[derive(PartialEq)]
pub struct Guard {
    deployment: String,
    generation: i64,
    baseline: Identity,
    candidate: Identity,
}

#[derive(PartialEq)]
struct Identity {
    uid: String,
    revision: Revision,
    number: NonZeroU64,
    template: k8s_openapi::api::core::v1::PodTemplateSpec,
}

fn live_uid(metadata: &kube::core::ObjectMeta) -> Result<String, String> {
    if metadata.deletion_timestamp.is_some() {
        return Err("rollout object is being deleted".into());
    }
    metadata
        .uid
        .clone()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| "missing rollout UID".into())
}

fn guarded(
    target: Target<'_>,
    found: &Deployment,
    listed: &[ReplicaSet],
) -> Result<(Rollout, Guard), String> {
    let deployment = live_uid(&found.metadata)?;
    let generation = found
        .metadata
        .generation
        .ok_or("missing Deployment generation")?;
    if found.spec.as_ref().and_then(|spec| spec.paused) != Some(true) {
        return Err(format!("Deployment {} must be paused", target.deployment));
    }
    if found
        .metadata
        .resource_version
        .as_deref()
        .unwrap_or_default()
        .is_empty()
    {
        return Err("missing Deployment resourceVersion".into());
    }
    let rollout = rollout(found, listed)?;
    let (baseline, candidate) = rollout
        .in_progress()
        .map_err(|e| e.message(target.deployment))?;
    let identity = |side: &ClusterRevision| -> Result<Identity, String> {
        let number = side.replica_set.revision;
        let mut matches = listed
            .iter()
            .filter(|rs| is_controlled_by(rs, &deployment))
            .filter(|rs| {
                rs.metadata
                    .annotations
                    .as_ref()
                    .and_then(|a| a.get(REVISION_ANNOTATION))
                    .and_then(|n| revision_number(n))
                    == Some(number)
            });
        let rs = matches.next().ok_or("missing rollout ReplicaSet")?;
        if matches.next().is_some() {
            return Err("ambiguous ReplicaSet revision".into());
        }
        Ok(Identity {
            uid: live_uid(&rs.metadata)?,
            revision: side.revision.clone(),
            number,
            template: rs
                .spec
                .as_ref()
                .and_then(|s| s.template.clone())
                .ok_or("missing ReplicaSet template")?,
        })
    };
    let baseline = identity(baseline)?;
    let candidate = identity(candidate)?;
    Ok((
        rollout,
        Guard {
            deployment,
            generation,
            baseline,
            candidate,
        },
    ))
}

pub fn read_gate(target: Target<'_>, timeout: Duration) -> Result<(Rollout, Guard), String> {
    block_on(timeout, async {
        let client = client(target.context).await?;
        let (found, listed) = read(&client, target).await?;
        guarded(target, &found, &listed)
    })
}

/// Rereads the paused Deployment and both ReplicaSets before one resourceVersion-conditional PUT.
pub fn write_change(
    target: Target<'_>,
    guard: &Guard,
    change: Change<'_>,
    deadline: Instant,
) -> Result<(), String> {
    let time_left = || crate::store::budget(deadline, Instant::now()).map_err(|e| e.to_string());
    let timeout = time_left()?;
    let attempted = std::cell::Cell::new(false);
    let result = block_on(timeout, async {
        let client = client(target.context).await?;
        let (found, listed) = read(&client, target).await?;
        if found.metadata.generation != Some(guard.generation) {
            return Err(format!(
                "Deployment {} changed while revgate judged it, from generation {} to {}",
                target.deployment,
                guard.generation,
                shown(found.metadata.generation)
            ));
        }
        let (_, current) = guarded(target, &found, &listed)?;
        if &current != guard {
            return Err("the Deployment or its rollout ReplicaSets changed".into());
        }
        let updated = changed(found, &listed, change)?;
        time_left()?;
        attempted.set(true);
        Api::<Deployment>::namespaced(client, target.namespace.as_str())
            .replace(target.deployment.as_str(), &PostParams::default(), &updated)
            .await
            .map_err(|error| {
                format!(
                    "cannot update Deployment {} in namespace {}: {}",
                    target.deployment,
                    target.namespace,
                    api_error(error)
                )
            })?;
        Ok(())
    });
    result.map_err(|error| {
        if attempted.get() {
            format!("{error}. Update unconfirmed, verify the Deployment before retrying")
        } else {
            error
        }
    })
}

fn shown(generation: Option<i64>) -> String {
    generation.map_or_else(|| "none".to_owned(), |g| g.to_string())
}

fn block_on<T>(
    timeout: Duration,
    work: impl Future<Output = Result<T, String>>,
) -> Result<T, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("cannot start the Kubernetes client: {error}"))?;
    let result = runtime.block_on(async {
        tokio::time::timeout(timeout, work)
            .await
            .unwrap_or_else(|_| {
                Err("the Kubernetes API did not answer within the timeout".to_owned())
            })
    });
    runtime.shutdown_background();
    result
}

async fn client(context: Option<&str>) -> Result<Client, String> {
    let config = match context {
        Some(context) => Config::from_kubeconfig(&KubeConfigOptions {
            context: Some(context.to_owned()),
            ..KubeConfigOptions::default()
        })
        .await
        .map_err(|error| format!("cannot use kubeconfig context {context}: {error}"))?,
        None => Config::infer()
            .await
            .map_err(|error| format!("cannot find a Kubernetes configuration: {error}"))?,
    };
    tokio::task::spawn_blocking(move || Client::try_from(config))
        .await
        .map_err(|error| format!("cannot create the Kubernetes client: {error}"))?
        .map_err(|error| format!("cannot create the Kubernetes client: {error}"))
}

async fn read(
    client: &Client,
    target: Target<'_>,
) -> Result<(Deployment, Vec<ReplicaSet>), String> {
    let Target {
        namespace,
        deployment,
        ..
    } = target;
    let found = Api::<Deployment>::namespaced(client.clone(), namespace.as_str())
        .get(deployment.as_str())
        .await
        .map_err(|error| {
            format!(
                "cannot read Deployment {deployment} in namespace {namespace}: {}",
                api_error(error)
            )
        })?;
    let selector = found
        .spec
        .as_ref()
        .map(|spec| spec.selector.clone())
        .unwrap_or_default();
    let selector = Selector::try_from(selector)
        .map_err(|error| format!("cannot read the selector of Deployment {deployment}: {error}"))?;
    let listed = Api::<ReplicaSet>::namespaced(client.clone(), namespace.as_str())
        .list(&ListParams::default().labels_from(&selector))
        .await
        .map_err(|error| {
            format!(
                "cannot list the ReplicaSets in namespace {namespace}: {}",
                api_error(error)
            )
        })?;
    Ok((found, listed.items))
}

/// `deployment` with `change` written to its spec. The template of an undo comes from the
/// ReplicaSet of the revision among those that `deployment` controls.
pub fn changed(
    mut deployment: Deployment,
    replica_sets: &[ReplicaSet],
    change: Change<'_>,
) -> Result<Deployment, String> {
    let name = deployment.metadata.name.clone().unwrap_or_default();
    let uid = deployment.metadata.uid.clone().unwrap_or_default();
    let spec = deployment
        .spec
        .as_mut()
        .ok_or("the Kubernetes API sent the Deployment without a spec")?;
    if let Change::Undo(revision) = change {
        let mut template = replica_sets
            .iter()
            .filter(|r| is_controlled_by(r, &uid))
            .find(|r| {
                r.metadata
                    .labels
                    .as_ref()
                    .and_then(|labels| labels.get(HASH_LABEL))
                    .is_some_and(|hash| hash == revision.as_str())
            })
            .and_then(|r| r.spec.as_ref())
            .and_then(|spec| spec.template.clone())
            .ok_or(format!(
                "Deployment {name} has no ReplicaSet with a Pod template of revision {revision}"
            ))?;
        if let Some(labels) = template.metadata.as_mut().and_then(|m| m.labels.as_mut()) {
            labels.remove(HASH_LABEL);
        }
        spec.template = template;
    }
    spec.paused = Some(false);
    Ok(deployment)
}

/// The revision number of `deployment` and the ReplicaSets that it controls, as
/// `replica_set_revisions` reads them.
pub fn rollout(deployment: &Deployment, replica_sets: &[ReplicaSet]) -> Result<Rollout, String> {
    Ok(Rollout {
        generation: deployment.metadata.generation,
        revision: deployment
            .metadata
            .annotations
            .as_ref()
            .and_then(|annotations| annotations.get(REVISION_ANNOTATION))
            .and_then(|text| revision_number(text)),
        replica_sets: replica_set_revisions(deployment, replica_sets)?,
    })
}

/// The text of a failed request: the code, reason, and message of the `Status` that the API
/// server answered with, or else the error of the client.
fn api_error(error: kube::Error) -> String {
    match error {
        kube::Error::Api(status) => format!(
            "the API server answered {} {}: {}",
            status.code,
            crate::trace::clean(&status.reason),
            crate::trace::clean(&status.message)
        ),
        other => other.to_string(),
    }
}

/// The ReplicaSets that `deployment` controls, by the UID in their controller owner reference.
/// A ReplicaSet of another owner is left out. A controlled ReplicaSet without a hash label
/// that `--baseline` accepts, without a whole revision number above zero, without
/// `spec.replicas`, or with a negative count is an error, and so are two ReplicaSets with one
/// hash.
pub fn replica_set_revisions(
    deployment: &Deployment,
    replica_sets: &[ReplicaSet],
) -> Result<Vec<ClusterRevision>, String> {
    let uid = deployment
        .metadata
        .uid
        .as_deref()
        .ok_or("the Kubernetes API sent the Deployment without a UID")?;
    let mut revisions: Vec<ClusterRevision> = Vec::new();
    for replica_set in replica_sets.iter().filter(|r| is_controlled_by(r, uid)) {
        let name = replica_set.metadata.name.as_deref().unwrap_or("");
        let revision = parse_replica_set(replica_set)
            .map_err(|error| format!("ReplicaSet {name}: {error}"))?;
        if revisions.iter().any(|r| r.revision == revision.revision) {
            return Err(format!(
                "two ReplicaSets of the Deployment carry {HASH_LABEL} {}",
                revision.revision
            ));
        }
        revisions.push(revision);
    }
    Ok(revisions)
}

fn is_controlled_by(replica_set: &ReplicaSet, uid: &str) -> bool {
    replica_set
        .metadata
        .owner_references
        .iter()
        .flatten()
        .any(|owner| owner.controller == Some(true) && owner.uid == uid)
}

fn parse_replica_set(replica_set: &ReplicaSet) -> Result<ClusterRevision, String> {
    let metadata = &replica_set.metadata;
    let hash = metadata
        .labels
        .as_ref()
        .and_then(|labels| labels.get(HASH_LABEL))
        .ok_or(format!("no {HASH_LABEL} label"))?;
    let revision = hash
        .parse()
        .map_err(|error| format!("label {HASH_LABEL}: {error}"))?;
    let number = metadata
        .annotations
        .as_ref()
        .and_then(|annotations| annotations.get(REVISION_ANNOTATION))
        .and_then(|text| revision_number(text))
        .ok_or(format!(
            "annotation {REVISION_ANNOTATION} is not a whole number above 0"
        ))?;
    let replicas = replica_set
        .spec
        .as_ref()
        .and_then(|spec| spec.replicas)
        .ok_or("no spec.replicas")?;
    let ready = replica_set
        .status
        .as_ref()
        .and_then(|status| status.ready_replicas)
        .unwrap_or(0);
    Ok(ClusterRevision {
        revision,
        replica_set: ReplicaSetState {
            revision: number,
            replicas: count("spec.replicas", replicas)?,
            ready_replicas: count("status.readyReplicas", ready)?,
        },
    })
}

fn revision_number(text: &str) -> Option<NonZeroU64> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

fn count(field: &str, value: i32) -> Result<u32, String> {
    u32::try_from(value).map_err(|_| format!("{field} is negative"))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
pub(crate) mod fixtures {
    use std::collections::BTreeMap;

    use k8s_openapi::api::apps::v1::{ReplicaSetSpec, ReplicaSetStatus};
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ObjectMeta, OwnerReference};

    use super::*;

    pub const UID: &str = "8f4c2a1e-0b7d-4c3e-9a5f-1d2e3f4a5b6c";

    #[derive(Debug, Clone)]
    pub struct Fields {
        pub owner: Option<(String, Option<bool>)>,
        pub hash: Option<String>,
        pub revision: Option<String>,
        pub replicas: Option<i32>,
        pub ready: Option<i32>,
    }

    impl Fields {
        pub fn valid(hash: &str, revision: u64, replicas: i32, ready: i32) -> Self {
            Self {
                owner: Some((UID.to_owned(), Some(true))),
                hash: Some(hash.to_owned()),
                revision: Some(revision.to_string()),
                replicas: Some(replicas),
                ready: Some(ready),
            }
        }
    }

    pub fn deployment() -> Deployment {
        Deployment {
            metadata: ObjectMeta {
                name: Some("checkout".to_owned()),
                uid: Some(UID.to_owned()),
                ..ObjectMeta::default()
            },
            ..Deployment::default()
        }
    }

    pub fn replica_set(index: usize, fields: &Fields) -> ReplicaSet {
        ReplicaSet {
            metadata: ObjectMeta {
                name: Some(format!("checkout-{index}")),
                labels: fields
                    .hash
                    .clone()
                    .map(|hash| BTreeMap::from([(HASH_LABEL.to_owned(), hash)])),
                annotations: fields
                    .revision
                    .clone()
                    .map(|revision| BTreeMap::from([(REVISION_ANNOTATION.to_owned(), revision)])),
                owner_references: fields.owner.clone().map(|(uid, controller)| {
                    vec![OwnerReference {
                        api_version: "apps/v1".to_owned(),
                        kind: "Deployment".to_owned(),
                        name: "checkout".to_owned(),
                        uid,
                        controller,
                        ..OwnerReference::default()
                    }]
                }),
                ..ObjectMeta::default()
            },
            spec: Some(ReplicaSetSpec {
                replicas: fields.replicas,
                ..ReplicaSetSpec::default()
            }),
            status: Some(ReplicaSetStatus {
                ready_replicas: fields.ready,
                ..ReplicaSetStatus::default()
            }),
        }
    }

    pub fn replica_sets(fields: &[Fields]) -> Vec<ReplicaSet> {
        fields
            .iter()
            .enumerate()
            .map(|(i, f)| replica_set(i, f))
            .collect()
    }

    pub fn cluster_revision(
        hash: &str,
        revision: u64,
        replicas: u32,
        ready: u32,
    ) -> ClusterRevision {
        ClusterRevision {
            revision: hash.parse().unwrap(),
            replica_set: ReplicaSetState {
                revision: NonZeroU64::new(revision).unwrap(),
                replicas,
                ready_replicas: ready,
            },
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use std::collections::BTreeMap;

    use super::fixtures::*;
    use super::*;

    fn read(fields: &[Fields]) -> Result<Vec<ClusterRevision>, String> {
        replica_set_revisions(&deployment(), &replica_sets(fields))
    }

    #[test]
    fn the_rollout_reads_the_revision_number_of_the_deployment() {
        let replica_sets = replica_sets(&[Fields::valid("a", 1, 1, 1)]);
        for (annotation, want) in [
            (Some("7"), NonZeroU64::new(7)),
            (Some("0"), None),
            (Some("x"), None),
            (None, None),
        ] {
            let mut found = deployment();
            found.metadata.annotations = annotation
                .map(|text| BTreeMap::from([(REVISION_ANNOTATION.to_owned(), text.to_owned())]));
            let read = rollout(&found, &replica_sets).unwrap();
            assert_eq!(read.revision, want, "{annotation:?}");
            assert_eq!(read.replica_sets, vec![cluster_revision("a", 1, 1, 1)]);
        }
        let mut other = deployment();
        other.metadata.uid = None;
        assert!(rollout(&other, &replica_sets).is_err());
    }

    #[test]
    fn a_controlled_replica_set_keeps_its_hash_revision_and_counts() {
        assert_eq!(
            read(&[
                Fields::valid("75bc9649b6", 1, 0, 0),
                Fields::valid("64b8d95f77", 2, 2, 1),
            ]),
            Ok(vec![
                cluster_revision("75bc9649b6", 1, 0, 0),
                cluster_revision("64b8d95f77", 2, 2, 1),
            ])
        );
    }

    #[test]
    fn a_missing_ready_count_is_zero_ready_pods() {
        let fields = Fields {
            ready: None,
            ..Fields::valid("75bc9649b6", 3, 1, 0)
        };
        assert_eq!(
            read(&[fields]),
            Ok(vec![cluster_revision("75bc9649b6", 3, 1, 0)])
        );
        let mut no_status = replica_set(0, &Fields::valid("75bc9649b6", 3, 1, 1));
        no_status.status = None;
        assert_eq!(
            replica_set_revisions(&deployment(), &[no_status]),
            Ok(vec![cluster_revision("75bc9649b6", 3, 1, 0)])
        );
    }

    #[test]
    fn a_replica_set_that_the_deployment_does_not_control_is_left_out() {
        let mine = Fields::valid("64b8d95f77", 2, 1, 1);
        for owner in [
            None,
            Some((
                "0d9c8b7a-0000-4000-8000-000000000000".to_owned(),
                Some(true),
            )),
            Some((UID.to_owned(), Some(false))),
            Some((UID.to_owned(), None)),
        ] {
            let other = Fields {
                owner: owner.clone(),
                hash: Some("not a hash".to_owned()),
                revision: None,
                ..mine.clone()
            };
            assert_eq!(
                read(&[other, mine.clone()]),
                Ok(vec![cluster_revision("64b8d95f77", 2, 1, 1)]),
                "{owner:?}"
            );
        }
    }

    #[test]
    fn a_controlled_replica_set_with_a_bad_field_is_an_error_that_names_it() {
        let valid = Fields::valid("64b8d95f77", 2, 1, 1);
        let broken = [
            Fields {
                hash: None,
                ..valid.clone()
            },
            Fields {
                hash: Some("64b8d95f77/x".to_owned()),
                ..valid.clone()
            },
            Fields {
                revision: None,
                ..valid.clone()
            },
            Fields {
                replicas: None,
                ..valid.clone()
            },
            Fields {
                replicas: Some(-1),
                ..valid.clone()
            },
            Fields {
                ready: Some(-1),
                ..valid.clone()
            },
        ];
        for fields in broken {
            let error = read(&[Fields::valid("75bc9649b6", 1, 0, 0), fields.clone()]).unwrap_err();
            assert!(
                error.contains("ReplicaSet checkout-1"),
                "{fields:?}: {error}"
            );
        }
    }

    #[test]
    fn a_revision_number_is_digits_above_zero() {
        for (text, number) in [
            ("1", Some(1)),
            ("42", Some(42)),
            ("007", Some(7)),
            ("18446744073709551615", Some(u64::MAX)),
        ] {
            let fields = Fields {
                revision: Some(text.to_owned()),
                ..Fields::valid("64b8d95f77", 1, 1, 1)
            };
            assert_eq!(
                read(&[fields]).ok(),
                number.map(|n| vec![cluster_revision("64b8d95f77", n, 1, 1)]),
                "{text:?}"
            );
        }
        for text in [
            "",
            "0",
            "00",
            "+1",
            "-1",
            "1.0",
            " 1",
            "1 ",
            "x",
            "18446744073709551616",
            "١",
        ] {
            let fields = Fields {
                revision: Some(text.to_owned()),
                ..Fields::valid("64b8d95f77", 1, 1, 1)
            };
            assert!(read(&[fields]).is_err(), "{text:?}");
        }
    }

    #[test]
    fn two_replica_sets_with_one_hash_are_an_error() {
        let error = read(&[
            Fields::valid("64b8d95f77", 1, 0, 0),
            Fields::valid("64b8d95f77", 2, 1, 1),
        ])
        .unwrap_err();
        assert!(error.contains("64b8d95f77"), "{error}");
    }

    #[test]
    fn a_deployment_without_a_uid_is_an_error() {
        let mut deployment = deployment();
        deployment.metadata.uid = None;
        assert!(
            replica_set_revisions(&deployment, &replica_sets(&[Fields::valid("a", 1, 1, 1)]))
                .is_err()
        );
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod properties {
    use std::collections::BTreeSet;

    use proptest::prelude::*;
    use proptest::test_runner::Config;

    use super::fixtures::*;
    use super::*;

    fn config() -> Config {
        Config {
            failure_persistence: None,
            ..Config::default()
        }
    }

    fn any_fields() -> impl Strategy<Value = Fields> {
        let owner = proptest::option::of((
            prop_oneof![Just(UID.to_owned()), "[a-f0-9-]{0,36}"],
            proptest::option::of(any::<bool>()),
        ));
        (
            owner,
            proptest::option::of(prop_oneof!["[a-f0-9]{10}", ".{0,70}"]),
            proptest::option::of(prop_oneof![
                (1u64..).prop_map(|n| n.to_string()),
                "[0-9+ .a-z-]{0,22}"
            ]),
            proptest::option::of(prop_oneof![0i32..5, any::<i32>()]),
            proptest::option::of(prop_oneof![0i32..5, any::<i32>()]),
        )
            .prop_map(|(owner, hash, revision, replicas, ready)| Fields {
                owner,
                hash,
                revision,
                replicas,
                ready,
            })
    }

    fn valid_hashes() -> impl Strategy<Value = Vec<String>> {
        proptest::collection::btree_set("[a-z0-9]{1,10}", 0..6)
            .prop_map(|hashes| hashes.into_iter().collect())
    }

    fn controlled(fields: &Fields) -> bool {
        fields.owner == Some((UID.to_owned(), Some(true)))
    }

    proptest! {
        #![proptest_config(config())]

        #[test]
        fn any_replica_sets_parse_or_fail_without_a_panic(fields in proptest::collection::vec(any_fields(), 0..6)) {
            let _ = replica_set_revisions(&deployment(), &replica_sets(&fields));
        }

        #[test]
        fn valid_replica_sets_read_back_in_any_order_and_others_are_left_out(
            hashes in valid_hashes(),
            states in proptest::collection::vec((1u64.., 0i32.., 0i32..), 6),
            others in proptest::collection::vec(any_fields(), 0..4),
            seed in any::<u64>(),
        ) {
            let mine: Vec<Fields> = hashes
                .iter()
                .zip(&states)
                .map(|(hash, &(revision, replicas, ready))| Fields::valid(hash, revision, replicas, ready))
                .collect();
            let others: Vec<Fields> = others.into_iter().filter(|f| !controlled(f)).collect();
            let mut all: Vec<Fields> = mine.iter().chain(&others).cloned().collect();
            let len = all.len().max(1);
            all.rotate_left(usize::try_from(seed).unwrap_or(0) % len);
            let read: BTreeSet<(String, u64, u32, u32)> = replica_set_revisions(&deployment(), &replica_sets(&all))
                .unwrap()
                .into_iter()
                .map(|r| (r.revision.to_string(), r.replica_set.revision.get(), r.replica_set.replicas, r.replica_set.ready_replicas))
                .collect();
            let want: BTreeSet<(String, u64, u32, u32)> = hashes
                .iter()
                .zip(&states)
                .map(|(hash, &(revision, replicas, ready))| {
                    (hash.clone(), revision, u32::try_from(replicas).unwrap(), u32::try_from(ready).unwrap())
                })
                .collect();
            prop_assert_eq!(read, want);
        }

        #[test]
        fn a_controlled_replica_set_is_read_exactly_when_every_field_is_valid(fields in any_fields()) {
            let fields = Fields { owner: Some((UID.to_owned(), Some(true))), ..fields };
            let valid_revision = fields
                .revision
                .as_deref()
                .filter(|text| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|text| text.parse::<u64>().ok())
                .filter(|&n| n > 0);
            let valid = fields.hash.as_deref().is_some_and(|h| h.parse::<crate::domain::Revision>().is_ok())
                && valid_revision.is_some()
                && fields.replicas.is_some_and(|n| n >= 0)
                && fields.ready.is_none_or(|n| n >= 0);
            let read = replica_set_revisions(&deployment(), &replica_sets(std::slice::from_ref(&fields)));
            prop_assert_eq!(read.is_ok(), valid, "{:?}: {:?}", fields, read);
        }
    }
}
