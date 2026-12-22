//! Property tests: applying the planned repairs converges the proxy.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

use proptest::prelude::*;

use super::tests::{id, maintenance, proxying};
use super::*;

/// What a service can expect, or what the proxy can hold, for one route id.
#[derive(Debug, Clone, Copy)]
enum Slot {
    Blue,
    Green,
    Maintenance,
    Unrecognized,
    Nothing,
}

fn slot() -> impl Strategy<Value = Slot> {
    prop_oneof![
        Just(Slot::Blue),
        Just(Slot::Green),
        Just(Slot::Maintenance),
        Just(Slot::Unrecognized),
        Just(Slot::Nothing),
    ]
}

const NAMES: [&str; 5] = ["a", "b", "c", "d", "e"];

fn route(name: &str, slot: Slot) -> Option<ProxyRoute> {
    match slot {
        Slot::Blue => Some(proxying(name, &format!("zefir-shop--{name}-blue"))),
        Slot::Green => Some(proxying(name, &format!("zefir-shop--{name}-green"))),
        Slot::Maintenance => Some(maintenance(name)),
        Slot::Unrecognized | Slot::Nothing => None,
    }
}

proptest! {
    #[test]
    fn applying_the_plan_converges_and_spares_the_rest(
        // `None`: the agent has no expectation for the route.
        expected in proptest::collection::vec(proptest::option::of(slot()), NAMES.len()),
        actual in proptest::collection::vec(slot(), NAMES.len()),
    ) {
        let expectations: Vec<ExpectedRoute> = NAMES
            .iter()
            .zip(&expected)
            .filter_map(|(name, slot)| {
                let slot = (*slot)?;
                Some(route(name, slot).map_or_else(
                    || ExpectedRoute::Absent(id(name)),
                    ExpectedRoute::Present,
                ))
            })
            .collect();
        let mut proxy: BTreeMap<RouteId, Option<ProxyRoute>> = NAMES
            .iter()
            .zip(&actual)
            .filter(|(_, slot)| !matches!(slot, Slot::Nothing))
            .map(|(name, slot)| (id(name), route(name, *slot)))
            .collect();
        let before = proxy.clone();
        let observed: Vec<ObservedRoute> = proxy
            .iter()
            .map(|(id, route)| ObservedRoute { id: id.clone(), route: route.clone() })
            .collect();

        let repairs = plan_route_repairs(&expectations, &observed);
        for repair in &repairs {
            match repair {
                RouteRepair::Create(route) => {
                    prop_assert!(!proxy.contains_key(&route.id));
                    proxy.insert(route.id.clone(), Some(route.clone()));
                }
                RouteRepair::Replace(route) => {
                    prop_assert!(proxy.contains_key(&route.id));
                    proxy.insert(route.id.clone(), Some(route.clone()));
                }
                RouteRepair::Remove(id) => {
                    prop_assert!(proxy.remove(id).is_some());
                }
            }
        }

        for expectation in &expectations {
            match expectation {
                ExpectedRoute::Present(route) => {
                    prop_assert_eq!(proxy.get(&route.id), Some(&Some(route.clone())));
                }
                ExpectedRoute::Absent(id) => prop_assert!(!proxy.contains_key(id)),
            }
        }
        for (id, route) in &before {
            if !expectations.iter().any(|e| e.id() == id) {
                prop_assert_eq!(proxy.get(id), Some(route));
            }
        }
        // Converged: a second pass has nothing to do.
        let observed: Vec<ObservedRoute> = proxy
            .iter()
            .map(|(id, route)| ObservedRoute { id: id.clone(), route: route.clone() })
            .collect();
        prop_assert!(plan_route_repairs(&expectations, &observed).is_empty());
    }
}
