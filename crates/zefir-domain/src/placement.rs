//! Placement: which nodes of the fleet a service runs on.
//!
//! A service is placed on one named node ([`Placement::Node`]) or on every node
//! carrying a set of tags ([`Placement::Tags`]). A service without a placement
//! runs on the fleet's default node (decision 1 of plan 0002): the local node
//! when the Control Plane runs an embedded agent, otherwise the only node.
//!
//! [`resolve`] turns a placement into node ids. It is pure: the caller passes a
//! view of the fleet ([`NodeView`]). Revoked nodes are never selected, and an
//! empty result is an error, so a deploy can never silently go nowhere.
//!
//! A deploy may further *narrow* the result with [`PlacementTargets`] (the
//! webhook's `targets`): the targets are intersected with the placement and can
//! never add a node the placement does not select, so a leaked webhook secret
//! cannot move a workload onto unintended nodes.

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use thiserror::Error;

use crate::{NodeId, NodeName, NodeRecord, NodeStatus, NodeTag, ValidationError};

/// Where a service runs.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Placement {
    /// Exactly the node with this name.
    Node(NodeName),
    /// Every node that carries **all** of these tags. Parsing never yields an
    /// empty set; an empty set built by hand would match every node.
    Tags(BTreeSet<NodeTag>),
}

impl Placement {
    const NODE_PREFIX: &'static str = "node:";
    const TAGS_PREFIX: &'static str = "tags:";

    /// Returns `true` if `node` satisfies the placement, whatever its status
    /// ([`resolve`] also excludes revoked nodes).
    #[must_use]
    pub fn matches(&self, node: &NodeView) -> bool {
        match self {
            Self::Node(name) => node.name == *name,
            Self::Tags(tags) => tags.is_subset(&node.tags),
        }
    }
}

/// The stable string form, used for persistence and the API: `node:<name>` or
/// `tags:<tag>,<tag>` (tags sorted, comma-separated).
impl fmt::Display for Placement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Node(name) => write!(f, "{}{name}", Self::NODE_PREFIX),
            Self::Tags(tags) => {
                f.write_str(Self::TAGS_PREFIX)?;
                for (i, tag) in tags.iter().enumerate() {
                    if i > 0 {
                        f.write_str(",")?;
                    }
                    f.write_str(tag.as_str())?;
                }
                Ok(())
            }
        }
    }
}

impl FromStr for Placement {
    type Err = ValidationError;

    /// Parses `node:<name>` or `tags:<tag>[,<tag>…]` (repeated tags are
    /// merged). Names and tags follow the slug rules of [`NodeName`] and
    /// [`NodeTag`]; no whitespace is allowed.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if let Some(name) = s.strip_prefix(Self::NODE_PREFIX) {
            return Ok(Self::Node(NodeName::new(name)?));
        }
        if let Some(list) = s.strip_prefix(Self::TAGS_PREFIX) {
            if list.is_empty() {
                return Err(ValidationError::new(
                    "placement",
                    s,
                    "a tag placement needs at least one tag",
                ));
            }
            let tags = list
                .split(',')
                .map(NodeTag::new)
                .collect::<Result<BTreeSet<_>, _>>()?;
            return Ok(Self::Tags(tags));
        }
        Err(ValidationError::new(
            "placement",
            s,
            "expected `node:<name>` or `tags:<tag>,<tag>`",
        ))
    }
}

/// What placement needs to know about a node of the fleet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeView {
    /// The node.
    pub id: NodeId,
    /// Its unique name.
    pub name: NodeName,
    /// Its tags.
    pub tags: BTreeSet<NodeTag>,
    /// Its lifecycle; revoked nodes are never selected.
    pub status: NodeStatus,
    /// `true` for the node the Control Plane runs on (the default node).
    pub local: bool,
}

impl From<&NodeRecord> for NodeView {
    fn from(record: &NodeRecord) -> Self {
        Self {
            id: record.node.id,
            name: record.node.name.clone(),
            tags: record.node.tags.clone(),
            status: record.status,
            local: record.local,
        }
    }
}

/// Narrows a placement for one deploy (the webhook's `targets`). An empty set
/// does not constrain; a non-empty one keeps only the nodes it selects. Both
/// sets apply together.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlacementTargets {
    /// When not empty, only nodes with one of these names.
    pub nodes: BTreeSet<NodeName>,
    /// When not empty, only nodes that carry all of these tags.
    pub tags: BTreeSet<NodeTag>,
}

impl PlacementTargets {
    /// No narrowing: every node the placement selects.
    #[must_use]
    pub fn all() -> Self {
        Self::default()
    }

    /// Returns `true` if the targets do not constrain anything.
    #[must_use]
    pub fn is_unconstrained(&self) -> bool {
        self.nodes.is_empty() && self.tags.is_empty()
    }

    /// Returns `true` if `node` is selected by the targets.
    #[must_use]
    pub fn matches(&self, node: &NodeView) -> bool {
        (self.nodes.is_empty() || self.nodes.contains(&node.name))
            && self.tags.is_subset(&node.tags)
    }
}

/// Why a placement selects no node.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PlacementError {
    /// The fleet has no node that is not revoked.
    #[error("no node is enrolled")]
    NoNodes,
    /// The service has no placement and the fleet has no default node: several
    /// nodes and none runs the Control Plane.
    #[error("{0} nodes are enrolled and none runs the control plane: set a placement")]
    Unplaced(usize),
    /// The placement names a node that does not exist or was revoked.
    #[error("node `{0}` does not exist or was revoked")]
    UnknownNode(NodeName),
    /// No node that is not revoked satisfies the placement.
    #[error("no node matches placement `{0}`")]
    NoMatch(Placement),
    /// The targets select none of the nodes the placement selects.
    #[error("the targets select none of the service's nodes")]
    NoTarget,
}

/// The nodes a service runs on: the nodes of `nodes` that are not revoked,
/// satisfy `placement` (or, without one, the default node: the local node,
/// otherwise the only node) and `targets`, sorted by name.
///
/// # Errors
///
/// A [`PlacementError`] when the result would be empty.
pub fn resolve(
    placement: Option<&Placement>,
    targets: &PlacementTargets,
    nodes: &[NodeView],
) -> Result<Vec<NodeId>, PlacementError> {
    let mut eligible: Vec<&NodeView> = nodes.iter().filter(|n| !n.status.is_revoked()).collect();
    eligible.sort_by(|a, b| a.name.cmp(&b.name));
    let placed: Vec<&NodeView> = match placement {
        Some(placement) => {
            let placed: Vec<_> = eligible
                .into_iter()
                .filter(|node| placement.matches(node))
                .collect();
            if placed.is_empty() {
                return Err(match placement {
                    Placement::Node(name) => PlacementError::UnknownNode(name.clone()),
                    Placement::Tags(_) => PlacementError::NoMatch(placement.clone()),
                });
            }
            placed
        }
        None => match eligible.iter().find(|node| node.local) {
            Some(local) => vec![*local],
            None => match eligible.as_slice() {
                [] => return Err(PlacementError::NoNodes),
                [only] => vec![*only],
                several => return Err(PlacementError::Unplaced(several.len())),
            },
        },
    };
    let selected: Vec<NodeId> = placed
        .into_iter()
        .filter(|node| targets.matches(node))
        .map(|node| node.id)
        .collect();
    if selected.is_empty() {
        return Err(PlacementError::NoTarget);
    }
    Ok(selected)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn tags(list: &[&str]) -> BTreeSet<NodeTag> {
        list.iter().map(|t| NodeTag::new(*t).unwrap()).collect()
    }

    fn node(name: &str, list: &[&str], status: NodeStatus, local: bool) -> NodeView {
        NodeView {
            id: NodeId::generate(),
            name: NodeName::new(name).unwrap(),
            tags: tags(list),
            status,
            local,
        }
    }

    fn names(ids: &[NodeId], nodes: &[NodeView]) -> Vec<String> {
        ids.iter()
            .map(|id| nodes.iter().find(|n| n.id == *id).unwrap().name.to_string())
            .collect()
    }

    fn fleet() -> Vec<NodeView> {
        vec![
            node("main", &["prod"], NodeStatus::Online, true),
            node("edge-2", &["prod", "arm64"], NodeStatus::Offline, false),
            node("edge-1", &["prod", "arm64"], NodeStatus::Pending, false),
            node("old", &["prod", "arm64"], NodeStatus::Revoked, false),
        ]
    }

    #[test]
    fn placements_round_trip_through_strings() {
        for text in ["node:edge-1", "tags:prod", "tags:arm64,prod"] {
            let placement: Placement = text.parse().unwrap();
            assert_eq!(placement.to_string(), text);
        }
        let merged: Placement = "tags:prod,arm64,prod".parse().unwrap();
        assert_eq!(merged, Placement::Tags(tags(&["arm64", "prod"])));
        assert_eq!(merged.to_string(), "tags:arm64,prod");
    }

    #[test]
    fn malformed_placements_are_refused() {
        for bad in [
            "",
            "edge-1",
            "node:",
            "node:Edge",
            "tags:",
            "tags:prod,",
            "tags:prod, arm64",
            "label:prod",
            "NODE:edge-1",
        ] {
            assert!(bad.parse::<Placement>().is_err(), "{bad:?} should fail");
        }
    }

    #[test]
    fn a_node_placement_selects_that_node() {
        let fleet = fleet();
        let placement = Placement::Node(NodeName::new("edge-2").unwrap());
        let ids = resolve(Some(&placement), &PlacementTargets::all(), &fleet).unwrap();
        assert_eq!(names(&ids, &fleet), ["edge-2"]);
    }

    #[test]
    fn a_revoked_or_unknown_node_is_an_error() {
        let fleet = fleet();
        for name in ["old", "ghost"] {
            let placement = Placement::Node(NodeName::new(name).unwrap());
            assert_eq!(
                resolve(Some(&placement), &PlacementTargets::all(), &fleet),
                Err(PlacementError::UnknownNode(NodeName::new(name).unwrap()))
            );
        }
    }

    #[test]
    fn tags_select_every_node_with_all_of_them_sorted_by_name() {
        let fleet = fleet();
        let both = Placement::Tags(tags(&["prod", "arm64"]));
        let ids = resolve(Some(&both), &PlacementTargets::all(), &fleet).unwrap();
        assert_eq!(names(&ids, &fleet), ["edge-1", "edge-2"]);

        let prod = Placement::Tags(tags(&["prod"]));
        let ids = resolve(Some(&prod), &PlacementTargets::all(), &fleet).unwrap();
        assert_eq!(names(&ids, &fleet), ["edge-1", "edge-2", "main"]);

        let gpu = Placement::Tags(tags(&["gpu"]));
        assert_eq!(
            resolve(Some(&gpu), &PlacementTargets::all(), &fleet),
            Err(PlacementError::NoMatch(gpu))
        );
    }

    #[test]
    fn without_a_placement_the_local_node_is_the_default() {
        let fleet = fleet();
        let ids = resolve(None, &PlacementTargets::all(), &fleet).unwrap();
        assert_eq!(names(&ids, &fleet), ["main"]);
    }

    #[test]
    fn without_a_placement_the_only_node_is_the_default() {
        let fleet = vec![
            node("edge-1", &[], NodeStatus::Online, false),
            node("old", &[], NodeStatus::Revoked, false),
        ];
        let ids = resolve(None, &PlacementTargets::all(), &fleet).unwrap();
        assert_eq!(names(&ids, &fleet), ["edge-1"]);
    }

    #[test]
    fn without_a_placement_several_remote_nodes_need_one() {
        let fleet = vec![
            node("edge-1", &[], NodeStatus::Online, false),
            node("edge-2", &[], NodeStatus::Online, false),
        ];
        assert_eq!(
            resolve(None, &PlacementTargets::all(), &fleet),
            Err(PlacementError::Unplaced(2))
        );
        let revoked = vec![node("old", &[], NodeStatus::Revoked, true)];
        assert_eq!(
            resolve(None, &PlacementTargets::all(), &revoked),
            Err(PlacementError::NoNodes)
        );
        assert_eq!(
            resolve(None, &PlacementTargets::all(), &[]),
            Err(PlacementError::NoNodes)
        );
    }

    #[test]
    fn targets_narrow_the_placement() {
        let fleet = fleet();
        let prod = Placement::Tags(tags(&["prod"]));
        let by_tag = PlacementTargets {
            tags: tags(&["arm64"]),
            ..PlacementTargets::all()
        };
        let ids = resolve(Some(&prod), &by_tag, &fleet).unwrap();
        assert_eq!(names(&ids, &fleet), ["edge-1", "edge-2"]);

        let by_name = PlacementTargets {
            nodes: [NodeName::new("main").unwrap()].into(),
            ..PlacementTargets::all()
        };
        let ids = resolve(Some(&prod), &by_name, &fleet).unwrap();
        assert_eq!(names(&ids, &fleet), ["main"]);
    }

    #[test]
    fn targets_never_widen_the_placement() {
        let fleet = fleet();
        let node = Placement::Node(NodeName::new("edge-1").unwrap());
        let elsewhere = PlacementTargets {
            nodes: [
                NodeName::new("main").unwrap(),
                NodeName::new("edge-2").unwrap(),
            ]
            .into(),
            ..PlacementTargets::all()
        };
        assert_eq!(
            resolve(Some(&node), &elsewhere, &fleet),
            Err(PlacementError::NoTarget)
        );
        let revoked = PlacementTargets {
            nodes: [NodeName::new("old").unwrap()].into(),
            ..PlacementTargets::all()
        };
        let prod = Placement::Tags(tags(&["prod"]));
        assert_eq!(
            resolve(Some(&prod), &revoked, &fleet),
            Err(PlacementError::NoTarget)
        );
        // The default node is narrowed too.
        assert_eq!(
            resolve(None, &elsewhere, &fleet).map(|ids| names(&ids, &fleet)),
            Ok(vec!["main".to_owned()])
        );
    }

    #[test]
    fn views_come_from_node_records() {
        let record = NodeRecord {
            node: crate::Node {
                id: NodeId::generate(),
                name: NodeName::new("edge-1").unwrap(),
                tags: tags(&["prod"]),
                created_at: crate::Timestamp::EPOCH,
            },
            status: NodeStatus::Offline,
            last_seen_at: None,
            local: false,
            agent_version: None,
            certificate: None,
            previous_certificate: None,
        };
        let view = NodeView::from(&record);
        assert_eq!(view.id, record.node.id);
        assert_eq!(view.name, record.node.name);
        assert_eq!(view.tags, record.node.tags);
        assert_eq!(view.status, NodeStatus::Offline);
        assert!(!view.local);
    }

    const TAGS: [&str; 4] = ["prod", "arm64", "gpu", "eu"];
    const NAMES: [&str; 6] = ["main", "edge-1", "edge-2", "edge-3", "edge-4", "edge-5"];

    fn status() -> impl Strategy<Value = NodeStatus> {
        prop::sample::select(NodeStatus::ALL.to_vec())
    }

    fn tag_set() -> impl Strategy<Value = BTreeSet<NodeTag>> {
        prop::sample::subsequence(TAGS.to_vec(), 0..=TAGS.len()).prop_map(|list| tags(&list))
    }

    /// A fleet of distinct names, at most one local node.
    fn arb_fleet() -> impl Strategy<Value = Vec<NodeView>> {
        prop::sample::subsequence(NAMES.to_vec(), 0..=NAMES.len())
            .prop_flat_map(|names| {
                let len = names.len();
                (
                    Just(names),
                    prop::collection::vec((tag_set(), status()), len),
                    prop::option::of(0..len.max(1)),
                )
            })
            .prop_map(|(names, attrs, local)| {
                names
                    .into_iter()
                    .zip(attrs)
                    .enumerate()
                    .map(|(i, (name, (tags, status)))| NodeView {
                        id: NodeId::generate(),
                        name: NodeName::new(name).unwrap(),
                        tags,
                        status,
                        local: local == Some(i),
                    })
                    .collect()
            })
    }

    fn arb_placement() -> impl Strategy<Value = Option<Placement>> {
        prop_oneof![
            Just(None),
            prop::sample::select(NAMES.to_vec())
                .prop_map(|name| Some(Placement::Node(NodeName::new(name).unwrap()))),
            tag_set()
                .prop_filter("tag placements are not empty", |t| !t.is_empty())
                .prop_map(|t| Some(Placement::Tags(t))),
        ]
    }

    fn arb_targets() -> impl Strategy<Value = PlacementTargets> {
        (
            prop::sample::subsequence(NAMES.to_vec(), 0..=3),
            prop::sample::subsequence(TAGS.to_vec(), 0..=2),
        )
            .prop_map(|(nodes, list)| PlacementTargets {
                nodes: nodes
                    .into_iter()
                    .map(|n| NodeName::new(n).unwrap())
                    .collect(),
                tags: tags(&list),
            })
    }

    proptest! {
        #[test]
        fn revoked_nodes_are_never_selected(
            fleet in arb_fleet(),
            placement in arb_placement(),
            targets in arb_targets(),
        ) {
            if let Ok(ids) = resolve(placement.as_ref(), &targets, &fleet) {
                prop_assert!(!ids.is_empty());
                for id in &ids {
                    let node = fleet.iter().find(|n| n.id == *id);
                    prop_assert!(node.is_some_and(|n| !n.status.is_revoked()));
                }
                let mut unique = ids.clone();
                unique.dedup();
                prop_assert_eq!(unique.len(), ids.len());
            }
        }

        #[test]
        fn narrowing_never_widens(
            fleet in arb_fleet(),
            placement in arb_placement(),
            targets in arb_targets(),
        ) {
            let narrowed = resolve(placement.as_ref(), &targets, &fleet);
            let full = resolve(placement.as_ref(), &PlacementTargets::all(), &fleet);
            match (&narrowed, &full) {
                (Ok(narrowed), Ok(full)) => {
                    prop_assert!(narrowed.iter().all(|id| full.contains(id)));
                    // Exactly the placed nodes the targets select.
                    let expected: Vec<NodeId> = full
                        .iter()
                        .copied()
                        .filter(|id| {
                            fleet.iter().any(|n| n.id == *id && targets.matches(n))
                        })
                        .collect();
                    prop_assert_eq!(narrowed, &expected);
                }
                // Narrowing cannot make an empty placement non-empty.
                (Ok(_), Err(_)) => prop_assert!(false, "targets widened an empty placement"),
                (Err(_), _) => {}
            }
            if targets.is_unconstrained() {
                prop_assert_eq!(narrowed, full);
            }
        }

        #[test]
        fn selected_nodes_satisfy_the_placement(
            fleet in arb_fleet(),
            placement in arb_placement(),
        ) {
            if let Ok(ids) = resolve(placement.as_ref(), &PlacementTargets::all(), &fleet) {
                let selected: Vec<&NodeView> = ids
                    .iter()
                    .filter_map(|id| fleet.iter().find(|n| n.id == *id))
                    .collect();
                if let Some(placement) = &placement {
                    prop_assert!(selected.iter().all(|n| placement.matches(n)));
                    // Every eligible node that matches is selected.
                    let eligible = fleet
                        .iter()
                        .filter(|n| !n.status.is_revoked() && placement.matches(n))
                        .count();
                    prop_assert_eq!(selected.len(), eligible);
                } else {
                    prop_assert_eq!(selected.len(), 1);
                }
                prop_assert!(selected.windows(2).all(|w| w[0].name < w[1].name));
            }
        }

        #[test]
        fn parsed_placements_round_trip(placement in arb_placement()) {
            if let Some(placement) = placement {
                let text = placement.to_string();
                prop_assert_eq!(text.parse::<Placement>().unwrap(), placement);
            }
        }
    }
}
