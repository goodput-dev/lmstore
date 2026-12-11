//! Every ```lmql code block in the README and the language docs must parse.
//!
//! A block holds one query. Fragments that are not complete queries (grammar
//! snippets, single stages) are tagged `text` instead of `lmql`.

use std::path::{Path, PathBuf};

use lmql_query::Parser;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Extract (line number, body) of every ```lmql block in a markdown file.
fn lmql_blocks(markdown: &str) -> Vec<(usize, String)> {
    let mut blocks = Vec::new();
    let mut current: Option<(usize, String)> = None;
    for (i, line) in markdown.lines().enumerate() {
        let trimmed = line.trim_start();
        match current.as_mut() {
            None if trimmed.starts_with("```lmql") => current = Some((i + 1, String::new())),
            None => {}
            Some(_) if trimmed.starts_with("```") => blocks.push(current.take().unwrap()),
            Some((_, body)) => {
                body.push_str(line);
                body.push('\n');
            }
        }
    }
    blocks
}

fn doc_files() -> Vec<PathBuf> {
    let root = repo_root();
    let mut files = vec![root.join("README.md"), root.join("docs/language.md")];
    let mut stack = vec![root.join("documentation/docs")];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read docs dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "md") {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

#[test]
fn lmql_code_blocks_in_docs_parse() {
    let root = repo_root();
    let mut failures = Vec::new();
    let mut checked = 0;
    for file in doc_files() {
        let text = std::fs::read_to_string(&file).expect("read markdown");
        let rel = file
            .strip_prefix(&root)
            .unwrap_or(&file)
            .display()
            .to_string();
        for (line, body) in lmql_blocks(&text) {
            checked += 1;
            if let Err(e) = Parser::parse_any(&body) {
                failures.push(format!("{rel}:{line}: {e}\n{body}"));
            }
        }
    }
    assert!(checked > 0, "no ```lmql blocks found");
    assert!(
        failures.is_empty(),
        "{} of {checked} ```lmql blocks fail to parse:\n\n{}",
        failures.len(),
        failures.join("\n")
    );
}
