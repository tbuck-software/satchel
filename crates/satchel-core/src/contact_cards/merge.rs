//! Three-way merge of a card edited here and on the server.
//!
//! `base` is the last state both sides agreed on. Lists merge by item, so two
//! devices adding different numbers never conflict; a scalar changed to two
//! different values on both sides does, and the local value is kept until the
//! user decides.

use super::{CardAddress, CardEmail, CardFields, CardPhone};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeOutcome {
    pub merged: CardFields,
    /// Field names (as in `CardFields`) changed differently on both sides.
    pub conflicts: Vec<&'static str>,
}

fn scalar(
    name: &'static str,
    base: &Option<String>,
    local: &Option<String>,
    remote: &Option<String>,
    conflicts: &mut Vec<&'static str>,
) -> Option<String> {
    if local == remote || remote == base {
        return local.clone();
    }
    if local == base {
        return remote.clone();
    }
    conflicts.push(name);
    local.clone()
}

fn list<T: Clone + PartialEq>(
    base: &[T],
    local: &[T],
    remote: &[T],
    key: impl Fn(&T) -> String,
) -> Vec<T> {
    let find = |items: &[T], wanted: &str| items.iter().find(|item| key(item) == wanted).cloned();
    let mut merged = Vec::new();
    for item in remote {
        let item_key = key(item);
        match (find(base, &item_key), find(local, &item_key)) {
            (Some(_), None) => {}
            (Some(base_item), Some(local_item)) => {
                merged.push(if local_item != base_item {
                    local_item
                } else {
                    item.clone()
                });
            }
            (None, Some(local_item)) => merged.push(local_item),
            (None, None) => merged.push(item.clone()),
        }
    }
    for item in local {
        let item_key = key(item);
        if find(remote, &item_key).is_some() {
            continue;
        }
        match find(base, &item_key) {
            // Removed on the server; keep it only if it was edited here.
            Some(base_item) if base_item == *item => {}
            _ => merged.push(item.clone()),
        }
    }
    merged
}

fn address_key(address: &CardAddress) -> String {
    format!(
        "{}|{}|{}|{}",
        address.street.as_deref().unwrap_or(""),
        address.city.as_deref().unwrap_or(""),
        address.postal_code.as_deref().unwrap_or(""),
        address.country.as_deref().unwrap_or("")
    )
    .to_lowercase()
}

fn phone_key(phone: &CardPhone) -> String {
    phone
        .value
        .chars()
        .filter(|ch| ch.is_ascii_digit() || *ch == '+')
        .collect()
}

pub fn merge(base: &CardFields, local: &CardFields, remote: &CardFields) -> MergeOutcome {
    let mut conflicts = Vec::new();
    let merged = CardFields {
        display_name: scalar(
            "display_name",
            &base.display_name,
            &local.display_name,
            &remote.display_name,
            &mut conflicts,
        ),
        given_name: scalar(
            "given_name",
            &base.given_name,
            &local.given_name,
            &remote.given_name,
            &mut conflicts,
        ),
        family_name: scalar(
            "family_name",
            &base.family_name,
            &local.family_name,
            &remote.family_name,
            &mut conflicts,
        ),
        organization: scalar(
            "organization",
            &base.organization,
            &local.organization,
            &remote.organization,
            &mut conflicts,
        ),
        job_title: scalar(
            "job_title",
            &base.job_title,
            &local.job_title,
            &remote.job_title,
            &mut conflicts,
        ),
        birthday: scalar(
            "birthday",
            &base.birthday,
            &local.birthday,
            &remote.birthday,
            &mut conflicts,
        ),
        notes: scalar(
            "notes",
            &base.notes,
            &local.notes,
            &remote.notes,
            &mut conflicts,
        ),
        emails: list(
            &base.emails,
            &local.emails,
            &remote.emails,
            |email: &CardEmail| email.value.clone(),
        ),
        phones: list(&base.phones, &local.phones, &remote.phones, phone_key),
        addresses: list(
            &base.addresses,
            &local.addresses,
            &remote.addresses,
            address_key,
        ),
        categories: list(
            &base.categories,
            &local.categories,
            &remote.categories,
            |value: &String| value.to_lowercase(),
        ),
    }
    .normalized();
    MergeOutcome { merged, conflicts }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(name: &str, emails: &[&str]) -> CardFields {
        CardFields {
            display_name: Some(name.into()),
            emails: emails
                .iter()
                .map(|value| CardEmail {
                    value: (*value).into(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
        .normalized()
    }

    #[test]
    fn independent_edits_merge_without_a_conflict() {
        let base = card("Ada", &["a@example.test"]);
        let mut local = base.clone();
        local.organization = Some("Engines".into());
        local.phones.push(CardPhone {
            value: "+44 1".into(),
            kind: None,
        });
        let mut remote = base.clone();
        remote.job_title = Some("Programmer".into());
        remote.emails.push(CardEmail {
            value: "b@example.test".into(),
            kind: None,
            primary: false,
        });
        let outcome = merge(&base, &local, &remote);
        assert!(outcome.conflicts.is_empty());
        assert_eq!(outcome.merged.organization.as_deref(), Some("Engines"));
        assert_eq!(outcome.merged.job_title.as_deref(), Some("Programmer"));
        assert_eq!(outcome.merged.emails.len(), 2);
        assert_eq!(outcome.merged.phones.len(), 1);
    }

    #[test]
    fn a_scalar_changed_two_ways_conflicts_and_keeps_the_local_value() {
        let base = card("Ada", &["a@example.test"]);
        let mut local = base.clone();
        local.display_name = Some("Ada L.".into());
        let mut remote = base.clone();
        remote.display_name = Some("Ada Lovelace".into());
        let outcome = merge(&base, &local, &remote);
        assert_eq!(outcome.conflicts, vec!["display_name"]);
        assert_eq!(outcome.merged.display_name.as_deref(), Some("Ada L."));
    }

    #[test]
    fn the_same_change_on_both_sides_is_not_a_conflict() {
        let base = card("Ada", &["a@example.test"]);
        let mut both = base.clone();
        both.display_name = Some("Ada Lovelace".into());
        assert!(merge(&base, &both, &both).conflicts.is_empty());
    }

    #[test]
    fn removals_apply_from_either_side_and_local_edits_survive_remote_removal() {
        let base = card(
            "Ada",
            &["a@example.test", "b@example.test", "c@example.test"],
        );
        let local = card("Ada", &["a@example.test", "c@example.test"]);
        let mut remote = card("Ada", &["a@example.test", "b@example.test"]);
        remote
            .emails
            .retain(|email| email.value != "c@example.test");
        let outcome = merge(&base, &local, &remote);
        let emails: Vec<_> = outcome
            .merged
            .emails
            .iter()
            .map(|email| email.value.as_str())
            .collect();
        assert_eq!(emails, vec!["a@example.test"]);

        let mut edited = base.clone();
        edited.emails[2].kind = Some("work".into());
        let outcome = merge(&base, &edited, &remote);
        assert!(outcome
            .merged
            .emails
            .iter()
            .any(|email| email.value == "c@example.test"));
    }
}
