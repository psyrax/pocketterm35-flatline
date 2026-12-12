//! Every @tr("...") string in ui/*.slint must have a non-empty Spanish translation.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

fn tr_strings(source: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = source;
    while let Some(start) = rest.find("@tr(\"") {
        let after = &rest[start + 5..];
        let mut text = String::new();
        let mut chars = after.chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => text.push(chars.next().unwrap_or('\\')),
                '"' => break,
                _ => text.push(c),
            }
        }
        found.push(text);
        rest = &after[1..];
    }
    found
}

fn po_translated(po: &str) -> HashSet<String> {
    let mut done = HashSet::new();
    let mut id: Option<String> = None;
    for line in po.lines() {
        if let Some(v) = line.strip_prefix("msgid \"") {
            id = Some(v.trim_end_matches('"').to_string());
        } else if let Some(v) = line.strip_prefix("msgstr \"") {
            if let Some(id) = id.take() {
                if !id.is_empty() && !v.trim_end_matches('"').is_empty() {
                    done.insert(id);
                }
            }
        }
    }
    done
}

#[test]
fn every_tr_string_has_a_spanish_translation() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let po = fs::read_to_string(root.join("translations/es/LC_MESSAGES/flatline-home.po")).unwrap();
    let done = po_translated(&po);
    let mut missing = Vec::new();
    for entry in fs::read_dir(root.join("ui")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "slint") {
            for s in tr_strings(&fs::read_to_string(&path).unwrap()) {
                if !done.contains(&s) {
                    missing.push(format!("{}: {s:?}", path.display()));
                }
            }
        }
    }
    assert!(missing.is_empty(), "untranslated strings:\n{}", missing.join("\n"));
}
