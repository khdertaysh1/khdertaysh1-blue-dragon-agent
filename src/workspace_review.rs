//! Explicit operator reviews of local evidence and JSON API descriptions.
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

type Operations = BTreeMap<(String, String), Value>;

fn operations(document: &Value) -> Result<Operations> {
    let version = document["openapi"]
        .as_str()
        .context("Expected an OpenAPI 3.x JSON document")?;
    ensure!(version.starts_with("3."), "Expected OpenAPI 3.x");
    let paths = document["paths"]
        .as_object()
        .context("Expected a paths object")?;
    let mut result = BTreeMap::new();
    for (path, item) in paths {
        if path.starts_with("x-") {
            continue;
        }
        ensure!(path.starts_with('/'), "Invalid OpenAPI path {path}");
        let item = item.as_object().context("Expected a Path Item object")?;
        ensure!(
            !item.contains_key("$ref"),
            "Referenced Path Item at {path} cannot be compared inline"
        );
        for method in [
            "get", "put", "post", "delete", "options", "head", "patch", "trace",
        ] {
            if let Some(operation) = item.get(method) {
                ensure!(
                    operation.is_object(),
                    "Expected an operation at {method} {path}"
                );
                result.insert((path.clone(), method.to_uppercase()), operation.clone());
            }
        }
    }
    Ok(result)
}

pub fn compare(old: &Value, new: &Value) -> Result<Value> {
    let before = operations(old)?;
    let after = operations(new)?;
    let mut changes = Vec::new();
    for key in before.keys().chain(after.keys()).collect::<BTreeSet<_>>() {
        let change = match (before.get(key), after.get(key)) {
            (None, Some(_)) => "added",
            (Some(_), None) => "removed",
            (Some(a), Some(b)) if a != b => "modified",
            _ => continue,
        };
        changes.push(json!({"path":key.0,"method":key.1,"change":change}));
    }
    Ok(
        json!({"scope":"Inline HTTP operation objects only. Inherited path fields, shared components and referenced schema contents are outside this comparison.", "before_operations":before.len(),"after_operations":after.len(),"changes":changes}),
    )
}

pub fn critic(checks: Value, plan: &crate::plan::Plan) -> Value {
    let mut gaps = Vec::new();
    if checks["declaration_state"] == "not_declared" {
        gaps.push(json!({"reason":"no_declared_checks"}));
    }
    for row in checks["checks"].as_array().into_iter().flatten() {
        if row["freshness"] != "matches_bounded_workspace_snapshot" {
            gaps.push(json!({"reason":row["freshness"],"criterion":row["criterion"]["label"]}));
        }
    }
    for step in &plan.steps {
        if step.status != "completed" || step.evidence_ids.is_empty() {
            gaps.push(json!({"step":step.title,"status":step.status,"reason":if step.status == "completed" {"missing_step_evidence"} else {"unfinished_step"}}));
        }
    }
    json!({"review":if gaps.is_empty() {"declared_evidence_present"} else {"gaps_found"},"gaps":gaps,"check_status":checks,"scope":"Recorded plan and declared checks against the current bounded workspace snapshot"})
}

/// Map saved diagnostics to declarations in the explicitly selected source version.
pub fn diagnostics(
    root: &std::path::Path,
    path: &std::path::Path,
    body: &str,
    report: &Value,
) -> Result<Value> {
    let matches_source =
        |candidate: &std::path::Path| root.join(candidate).canonicalize().is_ok_and(|p| p == path);
    let mut positions = Vec::new();
    if report["method"] == "textDocument/publishDiagnostics" {
        let params = &report["params"];
        let uri = reqwest::Url::parse(
            params["uri"]
                .as_str()
                .context("Expected diagnostic document URI")?,
        )?;
        let source = uri
            .to_file_path()
            .map_err(|_| anyhow::anyhow!("Expected local file URI"))?;
        ensure!(
            matches_source(&source),
            "Diagnostics refer to a different source file"
        );
        for item in params["diagnostics"]
            .as_array()
            .context("Expected diagnostics array")?
        {
            let line = item["range"]["start"]["line"]
                .as_u64()
                .and_then(|n| n.checked_add(1))
                .context("Invalid LSP line")?;
            positions.push((
                line,
                item["message"]
                    .as_str()
                    .context("Missing diagnostic message")?,
            ));
        }
    } else {
        let diagnostic = if report["reason"] == "compiler-message" {
            &report["message"]
        } else {
            report
        };
        let message = diagnostic["message"]
            .as_str()
            .context("Expected a rustc diagnostic or LSP publishDiagnostics notification")?;
        for span in diagnostic["spans"]
            .as_array()
            .context("Expected rustc diagnostic spans")?
        {
            let file = span["file_name"]
                .as_str()
                .context("Missing diagnostic path")?;
            if span["is_primary"] == true && matches_source(std::path::Path::new(file)) {
                positions.push((
                    span["line_start"]
                        .as_u64()
                        .context("Invalid rustc source line")?,
                    message,
                ));
            }
        }
    }
    let name = path.to_str().context("Expected UTF-8 source path")?;
    let (language, items, parse_errors, limited, _) = crate::intelligence::code::parse(name, body)?;
    let mut rows = Vec::new();
    for (line, message) in positions {
        let enclosing = items
            .iter()
            .filter(|item| {
                !matches!(item.kind.as_str(), "identifier" | "call" | "import")
                    && item.line as u64 <= line
                    && line <= item.end_line as u64
            })
            .min_by_key(|item| item.end_line - item.line);
        rows.push(json!({"line":line,"message":message,"enclosing_declaration":enclosing}));
    }
    Ok(
        json!({"source_sha256":crate::intelligence::code::hash(body.as_bytes()), "language":language, "parse_errors":parse_errors,"structure_limited":limited,"diagnostics":rows,"diagnostic_freshness":"supplied report; source version at emission unverified","mapping":"line-based syntactic containment"}),
    )
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Task {
    id: String,
    #[serde(default)]
    depends_on: BTreeSet<String>,
    #[serde(default)]
    completed: bool,
}

pub fn schedule(document: Value) -> Result<Value> {
    let tasks: Vec<Task> =
        serde_json::from_value(document).context("Expected a JSON array of tasks")?;
    ensure!(
        !tasks.is_empty() && tasks.len() <= 128,
        "Expected 1..128 tasks"
    );
    let ids: BTreeSet<_> = tasks.iter().map(|task| task.id.as_str()).collect();
    ensure!(ids.len() == tasks.len(), "Duplicate task ID");
    let completed: BTreeSet<_> = tasks
        .iter()
        .filter(|t| t.completed)
        .map(|t| t.id.clone())
        .collect();
    for task in &tasks {
        ensure!(!task.id.trim().is_empty(), "Empty task ID");
        ensure!(
            task.depends_on.iter().all(|id| ids.contains(id.as_str())),
            "Unknown dependency for {}",
            task.id
        );
        ensure!(
            !task.completed || task.depends_on.is_subset(&completed),
            "Completed task {} has unfinished dependencies",
            task.id
        );
    }
    let mut visited = BTreeSet::new();
    let mut layers = Vec::new();
    while visited.len() < tasks.len() {
        let next: Vec<_> = tasks
            .iter()
            .filter(|t| !visited.contains(&t.id) && t.depends_on.is_subset(&visited))
            .map(|t| t.id.clone())
            .collect();
        ensure!(!next.is_empty(), "Dependency cycle");
        visited.extend(next.iter().cloned());
        layers.push(next);
    }
    let ready: Vec<_> = tasks
        .iter()
        .filter(|t| !t.completed && t.depends_on.is_subset(&completed))
        .map(|t| &t.id)
        .collect();
    Ok(
        json!({"layers":layers,"ready":ready,"declared_completed":completed,"execution":"planning_only"}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dag_updates_frontier_and_rejects_invalid_dependencies() {
        let report = schedule(json!([{"id":"build","completed":true},{"id":"docs"},{"id":"test","depends_on":["build"]}])).unwrap();
        assert_eq!(report["ready"], json!(["docs", "test"]));
        assert_eq!(report["layers"], json!([["build", "docs"], ["test"]]));
        for bad in [
            json!([{"id":"a","depends_on":["a"]}]),
            json!([{"id":"a","depends_on":["missing"]}]),
            json!([{"id":"a"},{"id":"a"}]),
        ] {
            assert!(schedule(bad).is_err());
        }
    }

    #[test]
    fn maps_saved_rust_and_lsp_diagnostics_to_a_local_symbol() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("demo.rs");
        let body = "fn sample() {\n    todo!()\n}\n";
        std::fs::write(&path, body).unwrap();
        let uri = reqwest::Url::from_file_path(&path).unwrap().to_string();
        let lsp = json!({"method":"textDocument/publishDiagnostics","params":{"uri":uri,"diagnostics":[{"range":{"start":{"line":1,"character":1}},"message":"sample note"}]}});
        let rust = json!({"message":"sample note","spans":[{"is_primary":true,"file_name":"demo.rs","line_start":2}]});
        for record in [lsp, rust] {
            let report = diagnostics(dir.path(), &path, body, &record).unwrap();
            assert_eq!(report["diagnostics"][0]["line"], 2);
            assert_eq!(
                report["diagnostics"][0]["enclosing_declaration"]["name"],
                "sample"
            );
        }
    }

    #[test]
    fn compares_inline_operations_and_rejects_unresolved_path_items() {
        let old =
            json!({"openapi":"3.0.3","paths":{"/books":{"get":{},"post":{}, "parameters":[]}}});
        let new =
            json!({"openapi":"3.1.0","paths":{"/books":{"get":{"summary":"List books"},"put":{}}}});
        let report = compare(&old, &new).unwrap();
        assert_eq!(report["before_operations"], 2);
        assert_eq!(
            report["changes"],
            json!([
                {"method":"GET","path":"/books","change":"modified"},
                {"method":"POST","path":"/books","change":"removed"},
                {"method":"PUT","path":"/books","change":"added"}
            ])
        );
        assert!(compare(
            &old,
            &json!({"openapi":"3.1.0","paths":{"/books":{"$ref":"external.json"}}})
        )
        .is_err());
    }

    #[test]
    fn critic_distinguishes_missing_limited_and_observed_checks() {
        let plan = crate::plan::Plan::default();
        assert_eq!(
            critic(
                json!({"declaration_state":"not_declared","checks":[]}),
                &plan
            )["review"],
            "gaps_found"
        );
        for (freshness, verdict) in [
            ("missing_or_stale", "gaps_found"),
            ("snapshot_coverage_limited", "gaps_found"),
            (
                "matches_bounded_workspace_snapshot",
                "declared_evidence_present",
            ),
        ] {
            let status = json!({"declaration_state":"declared","checks":[{"freshness":freshness}]});
            assert_eq!(critic(status, &plan)["review"], verdict);
        }
    }
}
