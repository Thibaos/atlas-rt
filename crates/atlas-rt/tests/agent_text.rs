use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use syn::visit::{self, Visit};
use syn::{Attribute, Block, Field, ItemFn};

const AGENT_BYTES: usize = 1024;

const MANNERED_PHRASES: &[&str] = &[
    "dial worth turning",
    "earn their keep",
    "earns its keep",
    "earned their keep",
];

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the workspace root resolves")
}

fn text_files(dir: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();

        if name == "target" || name == ".git" || name == ".scratch" || name == "ext" {
            continue;
        }

        if path.is_dir() {
            text_files(&path, files);
            continue;
        }

        if matches!(
            path.extension().and_then(|extension| extension.to_str()),
            Some("md" | "rs" | "glsl" | "toml" | "ps1" | "yml" | "yaml")
        ) {
            files.push(path);
        }
    }
}

fn prose_files() -> Vec<PathBuf> {
    let root = root();
    let mut files = vec![
        root.join("AGENTS.md"),
        root.join("README.md"),
        root.join("GLOSSARY.md"),
        root.join("Cargo.toml"),
        root.join("clippy.toml"),
    ];

    for directory in ["docs", "crates", "scripts"] {
        text_files(&root.join(directory), &mut files);
    }

    files
}

fn local_links(markdown: &str) -> Vec<String> {
    let mut links = Vec::new();
    let mut rest = markdown;

    while let Some((_, after_open)) = rest.split_once("](") {
        let Some((target, after_close)) = after_open.split_once(')') else {
            break;
        };

        let target = target.split_whitespace().next().unwrap_or(target);

        if !target.starts_with("http://")
            && !target.starts_with("https://")
            && !target.starts_with('#')
        {
            links.push(
                target
                    .trim_matches('"')
                    .trim_start_matches('<')
                    .trim_end_matches('>')
                    .to_owned(),
            );
        }

        rest = after_close;
    }

    links
}

fn has_doc(attributes: &[Attribute]) -> bool {
    attributes
        .iter()
        .any(|attribute| attribute.path().is_ident("doc"))
}

struct DocAttrs {
    found: Vec<String>,
}

impl<'ast> Visit<'ast> for DocAttrs {
    fn visit_attribute(&mut self, attribute: &'ast Attribute) {
        if attribute.path().is_ident("doc") {
            self.found.push(String::from("doc attribute"));
        }
    }
}

fn docs_in_block(block: &Block) -> Vec<String> {
    let mut visitor = DocAttrs { found: Vec::new() };
    visitor.visit_block(block);
    visitor.found
}

struct SourceDocs {
    path: PathBuf,
    violations: Vec<String>,
}

impl<'ast> Visit<'ast> for SourceDocs {
    fn visit_item_fn(&mut self, item: &'ast ItemFn) {
        for doc in docs_in_block(&item.block) {
            self.violations.push(format!(
                "{}: doc comment inside a function: {doc}",
                self.path.display()
            ));
        }
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        for doc in docs_in_block(&item.block) {
            self.violations.push(format!(
                "{}: doc comment inside a method: {doc}",
                self.path.display()
            ));
        }
    }

    fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
        if let Some(block) = &item.default {
            for doc in docs_in_block(block) {
                self.violations.push(format!(
                    "{}: doc comment inside a trait method: {doc}",
                    self.path.display()
                ));
            }
        }
    }

    fn visit_field(&mut self, field: &'ast Field) {
        if has_doc(&field.attrs) {
            self.violations
                .push(format!("{}: doc comment on a field", self.path.display()));
        }

        visit::visit_field(self, field);
    }
}

#[test]
fn agent_text_has_no_em_dashes() {
    let mut failures = Vec::new();

    for path in prose_files() {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };

        if text.contains('\u{2014}') {
            failures.push(path.display().to_string());
        }
    }

    assert!(failures.is_empty(), "em dashes found in {failures:?}");
}

#[test]
fn agent_text_has_no_known_mannered_phrases() {
    let mut failures = Vec::new();

    for path in prose_files()
        .iter()
        .filter(|path| path.extension().is_some_and(|extension| extension == "md"))
    {
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        let lower = text.to_lowercase();

        for phrase in MANNERED_PHRASES {
            if lower.contains(phrase) {
                failures.push(format!("{}: {phrase}", path.display()));
            }
        }
    }

    assert!(
        failures.is_empty(),
        "known mannered phrases found in {failures:?}"
    );
}

#[test]
fn agent_instructions_stay_within_the_context_budget() {
    let agents = fs::read(root().join("AGENTS.md")).expect("AGENTS.md is readable");

    assert!(
        agents.len() <= AGENT_BYTES,
        "AGENTS.md is {} bytes, over the {AGENT_BYTES}-byte context budget",
        agents.len()
    );
}

#[test]
fn agent_instructions_link_only_to_existing_files() {
    let root = root();
    let mut failures = Vec::new();

    for path in [
        root.join("AGENTS.md"),
        root.join("README.md"),
        root.join("GLOSSARY.md"),
    ] {
        let text = fs::read_to_string(&path).expect("the document is readable");

        for target in local_links(&text) {
            let target = target.split('#').next().unwrap_or(&target);
            if !path
                .parent()
                .expect("the document has a parent")
                .join(target)
                .exists()
            {
                failures.push(format!("{} -> {target}", path.display()));
            }
        }
    }

    assert!(
        failures.is_empty(),
        "documents point at missing files: {failures:?}"
    );
}

#[test]
fn every_adr_has_a_status_and_valid_links() {
    let root = root();
    let mut failures = Vec::new();

    for entry in fs::read_dir(root.join("docs/adr")).expect("the ADR directory is readable") {
        let path = entry.expect("the ADR entry is readable").path();
        if path.extension().is_none_or(|extension| extension != "md") {
            continue;
        }

        let text = fs::read_to_string(&path).expect("the ADR is readable");
        if !text.lines().any(|line| line.trim() == "## Status") {
            failures.push(format!("{}: missing ## Status", path.display()));
        }

        for target in local_links(&text) {
            let target = target.split('#').next().unwrap_or(&target);
            if !path
                .parent()
                .expect("the ADR has a parent")
                .join(target)
                .exists()
            {
                failures.push(format!("{} -> {target}", path.display()));
            }
        }
    }

    assert!(failures.is_empty(), "ADR contract failures: {failures:?}");
}

#[test]
fn glossary_entries_are_unique_and_name_their_avoided_words() {
    let glossary =
        fs::read_to_string(root().join("GLOSSARY.md")).expect("the glossary is readable");
    let mut names = BTreeSet::new();
    let mut current: Option<(String, String)> = None;
    let mut entries = Vec::new();
    let mut failures = Vec::new();

    for line in glossary.lines() {
        if let Some((term, rest)) = line
            .strip_prefix("**")
            .and_then(|line| line.split_once("**:"))
        {
            if let Some(entry) = current.take() {
                entries.push(entry);
            }

            if !names.insert(term.to_owned()) {
                failures.push(format!("{term}: duplicate entry"));
            }

            current = Some((term.to_owned(), rest.to_owned()));
        } else if let Some((_, body)) = &mut current {
            body.push_str(line);
            body.push('\n');
        }
    }

    if let Some(entry) = current {
        entries.push(entry);
    }

    for (name, body) in entries {
        if !body.contains("_Avoid_:") || body.contains("_Avoid_: \n") || body.ends_with("_Avoid_:")
        {
            failures.push(format!("{name}: missing avoided words"));
        }
    }

    assert!(
        failures.is_empty(),
        "glossary contract failures: {failures:?}"
    );
}

#[test]
fn code_has_no_doc_comments_inside_functions_or_on_fields() {
    let mut failures = Vec::new();

    for path in prose_files()
        .iter()
        .filter(|path| path.extension().is_some_and(|extension| extension == "rs"))
    {
        let text = fs::read_to_string(path).expect("the source is readable");
        let file = syn::parse_file(&text).expect("the source parses");
        let mut docs = SourceDocs {
            path: path.clone(),
            violations: Vec::new(),
        };
        docs.visit_file(&file);
        failures.extend(docs.violations);
    }

    assert!(
        failures.is_empty(),
        "source documentation contract failures: {failures:?}"
    );
}

#[test]
fn the_tree_is_rustfmt_clean() {
    let status = Command::new("cargo")
        .args(["fmt", "--all", "--", "--check"])
        .current_dir(root())
        .status()
        .expect("cargo fmt runs");

    assert!(status.success(), "cargo fmt --all -- --check failed");
}
