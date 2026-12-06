//! The contacts tool: `find_contacts`, by name or address.
//!
//! It looks through everyone in the account's stored mail, the people the user writes to
//! first, and then through the contacts the account's provider has listed. Every word asked
//! for must be in the name or the address, in any case and any order. The user isn't one of
//! their own contacts.

use std::collections::HashSet;

use exo_ai::agent::ToolSpec;
use serde_json::{Value, json};

use super::{Args, Found, Outcome, Toolbox, count_of, fit_list, one_line, schema, store_failed};

/// The most characters of an address in a result. No address a server takes is longer.
const LONGEST_ADDRESS: usize = 254;

/// The contacts tool, as a run lists it.
pub(super) fn specs() -> Vec<ToolSpec> {
    vec![ToolSpec {
        name: "find_contacts",
        description: "Finds people by part of a name or an address, among everyone in the account's stored mail and its saved contacts, the people the user writes to most first. Every word of the query must be in the name or the address. `more` says there were more than the limit."
            .to_owned(),
        schema: schema(
            json!({
                "query": { "type": "string", "description": "Part of a name or of an address." },
                "limit": { "type": "integer", "minimum": 1, "maximum": 25, "description": "The most contacts to return. 10 when left out." },
            }),
            &["query"],
        ),
    }]
}

/// `find_contacts`: the people whose name or address holds every word of the query.
pub(super) async fn find_contacts(toolbox: &Toolbox, arguments: &Value) -> Outcome {
    let args = Args::read(arguments, &["query", "limit"])?;
    let words: Vec<String> = args
        .text("query")?
        .split_whitespace()
        .map(str::to_lowercase)
        .collect();
    let limit = usize::try_from(args.number("limit", 1..=25, 10)?).unwrap_or(10);
    let store = toolbox.store();

    // Everyone in stored mail, the highest score first, then whoever else the provider lists.
    let mut scored = store.address_book().await.map_err(store_failed)?;
    scored.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.email.cmp(&b.email))
    });
    let mut people: Vec<(Option<String>, String)> = scored
        .into_iter()
        .map(|contact| (contact.name, contact.email))
        .collect();
    if let Some(listed) = store.contacts().await.map_err(store_failed)? {
        people.extend(
            listed
                .contacts()
                .map(|contact| (contact.name.clone(), contact.email.clone())),
        );
    }

    let me = toolbox.me().to_lowercase();
    let mut seen = HashSet::new();
    let mut found: Vec<Value> = Vec::new();
    let mut more = false;
    for (name, email) in people {
        let address = email.to_lowercase();
        if address.is_empty() || address == me {
            continue;
        }
        let name = name.filter(|name| !name.trim().is_empty());
        let text = format!(
            "{}\n{address}",
            name.as_deref().unwrap_or_default().to_lowercase()
        );
        if !words.iter().all(|word| text.contains(word.as_str())) || !seen.insert(address) {
            continue;
        }
        if found.len() == limit {
            more = true;
            break;
        }
        // A name of nothing that shows is no name.
        let name = name
            .as_deref()
            .map(|name| one_line(name, 100))
            .filter(|name| !name.is_empty());
        found.push(json!({
            "name": name,
            "email": one_line(&email, LONGEST_ADDRESS),
        }));
    }
    let mut data = json!({ "contacts": found, "more": more });
    if fit_list(&mut data, "contacts") {
        more = true;
        data["more"] = json!(true);
    }
    let found = data["contacts"].as_array().map_or(0, Vec::len);
    Ok(Found {
        data,
        summary: count_of(found, "contact", more),
        cut_short: more,
    })
}
