//! A final-answer boundary for observable facts. Model prose never supplies a
//! field value, status, command result or post-action observation in this view.
use crate::{reasoning::claims, session::Session};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// The model can nominate scalar facts from any tool without supplying the
/// surrounding prose as proof. The rendered subject is the audited invocation.
/// These are observations at the time of the call, including for MCP/delegates;
/// a value returned by a tool does not establish real-world causality.
pub(crate) fn checked_claims(session: &Session, start: usize, answer: &str) -> Option<String> {
    if !answer.contains("\"blue_dragon_claims\"") {
        return None;
    }
    let body = answer
        .trim()
        .strip_prefix("```json")
        .and_then(|v| v.strip_suffix("```"))
        .unwrap_or(answer)
        .trim();
    let envelope: Value = serde_json::from_str(body).ok()?;
    let claims = envelope.get("blue_dragon_claims")?.as_array()?;
    if claims.is_empty() || claims.len() > 32 {
        return Some("Unverified report: expected 1–32 recorded observations.".into());
    }
    let mut lines = Vec::new();
    for claim in claims {
        let id = claim["id"].as_str().unwrap_or("");
        let pointer = claim["pointer"].as_str().unwrap_or("");
        let current = session
            .observations
            .iter()
            .any(|o| o.id == id && o.message_index > start);
        let evidence = current
            .then(|| crate::audit::paired_request_for(session, id).ok())
            .flatten();
        let valid = evidence.filter(|(name, args, r)| {
            name == claim["tool"].as_str().unwrap_or("")
                && claim["input"].is_object()
                && args == &claim["input"]
                && pointer.starts_with('/')
                && pointer.len() <= 256
                && !claims::is_historical(r)
                && !claims::unverified_execution(r)
                && claim.get("equals").is_some_and(|v| {
                    !v.is_null()
                        && !v.is_array()
                        && !v.is_object()
                        && v.to_string().len() <= 512
                        && r.pointer(pointer) == Some(v)
                })
        });
        if let Some((name, args, result)) = valid {
            // The evidence ID binds the full arguments. Include the ordinary target
            // for readability without republishing arbitrary MCP inputs or cookies.
            let target = args
                .get("path")
                .or_else(|| args.get("selector"))
                .or_else(|| args.get("program"))
                .or_else(|| args.get("action"));
            lines.push(format!(
                "[{id}] {name} {} {pointer} = {}",
                target.map(Value::to_string).unwrap_or_default(),
                result.pointer(pointer)?
            ));
        } else {
            lines.push(format!(
                "Claim {}: unverified (no matching current tool/input/property/value)",
                lines.len() + 1
            ));
        }
    }
    Some(lines.join("\n"))
}

#[derive(Default)]
struct Facts {
    files: BTreeMap<String, String>,
    saves: BTreeMap<String, String>,
    traffic: Vec<String>,
    clicks: Vec<String>,
    commands: Vec<String>,
    pending_click: Option<usize>,
    evaluations: Vec<String>,
    limited: bool,
    capture_filter: Option<CaptureFilter>,
}

#[derive(Clone, Default)]
struct CaptureFilter {
    filenames: Vec<String>,
    failed_scripts: bool,
}

impl CaptureFilter {
    fn from_prompt(prompt: &str) -> Self {
        let lower = prompt.to_ascii_lowercase();
        let filenames = prompt
            .split(|c: char| !c.is_alphanumeric() && !matches!(c, '.' | '-' | '_' | '~'))
            .map(|w| w.trim_end_matches('.'))
            .filter(|w| {
                w.to_ascii_lowercase().ends_with(".js") || w.to_ascii_lowercase().ends_with(".mjs")
            })
            .map(str::to_owned)
            .collect();
        Self {
            filenames,
            failed_scripts: (lower.contains("failed javascript request")
                || lower.contains("failed script request"))
                && !lower.contains("including")
                && !lower.contains("successful"),
        }
    }

    fn accepts(&self, url: &reqwest::Url, row: &Value, script: bool) -> bool {
        let filename = url
            .path_segments()
            .and_then(|mut segments| segments.next_back());
        (self.filenames.is_empty()
            || self
                .filenames
                .iter()
                .any(|name| Some(name.as_str()) == filename))
            && (!self.failed_scripts
                || (script
                    && (row["outcome"] == "failure_observed"
                        || row["status"].as_u64().is_some_and(|s| s >= 400))))
    }
}

#[derive(Default)]
pub(crate) struct Request {
    field: Option<String>,
    network: bool,
    commands: bool,
    scripts_only: bool,
    named_captures: Vec<String>,
    named_only: bool,
    capture_filter: CaptureFilter,
}

impl Request {
    pub fn parse(prompt: &str) -> Option<Self> {
        let lower = prompt.to_lowercase();
        if ![
            "report",
            "return",
            "read ",
            "extract",
            "value",
            "evidence",
            "what is",
            "قيمة",
            "اقرأ",
            "اقرألي",
            "تقرير",
        ]
        .iter()
        .any(|w| lower.contains(w))
        {
            return None;
        }
        let words = prompt
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>();
        let field = words.iter().enumerate().find_map(|(i, w)| {
            let previous = i
                .checked_sub(1)
                .and_then(|j| words.get(j))
                .map(|s| s.to_ascii_lowercase());
            let next = words.get(i + 1).map(|s| s.to_ascii_lowercase());
            // In "which exact field changed", the following word is a verb.
            // The comparison itself must determine the unknown field name.
            let mut prefix = words[..i.saturating_sub(1)].iter().rev().copied();
            let question = prefix.find(|w| !["exact", "specific"].iter().any(|a| w.eq_ignore_ascii_case(a)));
            if matches!(previous.as_deref(), Some("field" | "key"))
                && question.is_some_and(|w| w.eq_ignore_ascii_case("which") || w.eq_ignore_ascii_case("what"))
            {
                return None;
            }
            let named = matches!(
                previous.as_deref(),
                Some("field" | "key" | "after" | "الحقل" | "حقل")
            ) || (w.contains('_')
                && w.chars()
                    .all(|c| c.is_ascii_uppercase() || c == '_' || c.is_ascii_digit()));
            let identifier = ![
                "is", "the", "a", "and", "or", "of", "in", "from", "named", "called", "value",
                "for", "to",
            ]
            .contains(&w.to_ascii_lowercase().as_str())
                && w.len() <= 80
                && w.starts_with(|c: char| c.is_ascii_alphabetic())
                && w.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            (identifier
                && named
                && (matches!(
                    next.as_deref(),
                    Some("value" | "field" | "if" | "assignment")
                ) || prompt.contains(&format!("{w}="))
                    || matches!(previous.as_deref(), Some("field" | "key" | "الحقل" | "حقل"))))
            .then(|| (*w).to_owned())
        });
        let reporting = ["report", "observed", "evidence", "تقرير", "الدليل", "الأدلة"]
            .iter()
            .any(|s| lower.contains(s));
        let network =
            reporting && (lower.contains("http status") || lower.contains("response status"));
        let commands = reporting
            && lower.contains("exit code")
            && (lower.contains("rerun") || lower.contains("before and after"));
        (field.is_some() || network || commands).then(|| Self {
            capture_filter: CaptureFilter::from_prompt(prompt),
            named_only: lower.contains("only the retained capture")
                || lower.contains("only the existing network capture")
                || words.windows(2).any(|w| {
                    w[0].starts_with('E')
                        && w[0][1..].bytes().all(|b| b.is_ascii_digit())
                        && w[1].eq_ignore_ascii_case("only")
                }),
            named_captures: words
                .iter()
                .filter(|w| {
                    w.len() == 7 && w.starts_with('E') && w[1..].bytes().all(|b| b.is_ascii_digit())
                })
                .map(|w| (*w).to_owned())
                .collect(),
            field,
            network,
            commands,
            scripts_only: lower.contains("javascript") || lower.contains("each script"),
        })
    }

    pub fn factual_answer(&self, prompt: &str) -> bool {
        let lower = prompt.to_lowercase();
        (self.field.is_some() || self.network)
            && ![
                "header",
                "cookie",
                "console",
                "quote",
                "excerpt",
                "thumbnail",
                "screenshot",
                "coverage",
                "expected",
                "reason",
                "why",
                "diagnos",
            ]
            .iter()
            .any(|w| lower.contains(w))
            && !self.commands
            && ![
                "explain", "diagnos", "analy", "why ", "fix ", "اشرح", "حلل", "صلح",
            ]
            .iter()
            .any(|w| lower.contains(w))
    }

    pub fn render(&self, session: &Session, start: usize) -> Option<String> {
        let mut facts = Facts::default();
        for obs in &session.observations {
            let previous = obs.message_index <= start;
            if previous
                && !(self.network && obs.tool == "browser" && self.named_captures.contains(&obs.id))
            {
                continue;
            }
            if !matches!(
                obs.tool.as_str(),
                "read_file"
                    | "read_file_window"
                    | "browser"
                    | "web_fetch"
                    | "run_command"
                    | "edit_file"
                    | "multi_edit_file"
                    | "write_file"
            ) {
                continue;
            }
            if let Ok((name, args, r)) = crate::audit::paired_request_for(session, &obs.id) {
                if previous && args["action"] != "network" {
                    continue;
                }
                if self.named_only
                    && self.network
                    && !self.named_captures.is_empty()
                    && (args["action"] == "network" || name == "web_fetch")
                    && !self.named_captures.contains(&obs.id)
                {
                    continue;
                }
                facts.capture_filter = self
                    .named_captures
                    .contains(&obs.id)
                    .then(|| self.capture_filter.clone());
                let traffic_start = facts.traffic.len();
                facts.observe(self.field.as_deref(), &name, &args, &r, &obs.id);
                if previous {
                    for row in &mut facts.traffic[traffic_start..] {
                        row.push_str(" (historical capture)");
                    }
                }
            }
        }
        let mut lines = Vec::new();
        if let Some(key) = &self.field {
            for (file, result) in &facts.files {
                lines.push(format!("{file} · {key}: {result}"));
            }
            for (file, save) in &facts.saves {
                lines.push(format!("{file} · save: {save}"));
            }
            if lines.is_empty() {
                lines.push(format!(
                    "{key}: unverified (no paired disk read in this request)"
                ));
            }
        }
        if self.network {
            if self.scripts_only {
                facts
                    .traffic
                    .retain(|line| !line.starts_with("other resource "));
            }
            if facts.traffic.is_empty() {
                lines.push("HTTP status: unverified for requested resources".into());
            }
            lines.extend(facts.traffic);
        }
        lines.extend(facts.clicks);
        lines.extend(facts.evaluations);
        if self.commands {
            if facts.commands.is_empty() {
                lines.push("Command exit: unverified".into());
            }
            lines.extend(facts.commands);
        }
        if facts.limited {
            lines.push("Output bounded; additional observations remain in the transcript.".into());
        }
        (!lines.is_empty()).then(|| lines.join("\n"))
    }
}

// Extract literal line assignments or top-level JSON members. The answer states
// the scope of a negative result; arbitrary JavaScript is never evaluated here.
fn field_fact(key: &str, content: &str, full: bool) -> String {
    if !full {
        return "unverified (partial read)".into();
    }
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(content) {
        return map
            .get(key)
            .map_or_else(|| "absent (top-level JSON field)".into(), |v| scalar(v));
    }
    if content.contains(key) && content.contains("const") && content.len() <= 256 * 1024 {
        if let Some(value) = declared_string(key, content) {
            return value;
        }
    }
    let mut values = Vec::new();
    for line in content.lines() {
        let line = line.trim();
        let line = line
            .strip_prefix("//")
            .or_else(|| line.strip_prefix('#'))
            .unwrap_or(line)
            .trim_start();
        if let Some(value) = line
            .strip_prefix(key)
            .and_then(|s| s.trim_start().strip_prefix('='))
        {
            if value.starts_with('=') || value.starts_with('>') {
                continue;
            }
            values.push(value.trim());
        }
    }
    match values.as_slice() {
        [] if content
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .any(|w| w == key) =>
        {
            "unverified (name occurs outside a supported binding)".into()
        }
        [] => "absent (no literal field assignment in full read)".into(),
        [v] => scalar(&json!(v)),
        _ => "unverified (multiple assignments)".into(),
    }
}

// Read top-level constant initializers without evaluating the module.
fn declared_string(key: &str, content: &str) -> Option<String> {
    use oxc_ast::ast::{Declaration, Expression, Statement, VariableDeclarationKind};
    let arena = oxc_allocator::Allocator::default();
    let parsed = oxc_parser::Parser::new(&arena, content, oxc_span::SourceType::mjs()).parse();
    if parsed.panicked || !parsed.errors.is_empty() {
        return None;
    }
    let mut result = None;
    for stmt in &parsed.program.body {
        let decl = match stmt {
            Statement::VariableDeclaration(v) => v,
            Statement::ExportNamedDeclaration(export) => match &export.declaration {
                Some(Declaration::VariableDeclaration(v)) => v,
                _ => continue,
            },
            _ => continue,
        };
        for binding in &decl.declarations {
            if binding
                .id
                .get_binding_identifier()
                .is_none_or(|id| id.name.as_str() != key)
            {
                continue;
            }
            if result.is_some() {
                return Some("unverified (multiple declarations)".into());
            }
            result = Some(match (&binding.init, decl.kind) {
                (Some(Expression::StringLiteral(literal)), VariableDeclarationKind::Const) => {
                    scalar(&json!(literal.value.as_str()))
                }
                _ => "unverified (not a literal constant)".into(),
            });
        }
    }
    result
}

fn scalar(v: &Value) -> String {
    if v.is_object() || v.is_array() || v.to_string().len() > 512 {
        return "unverified (not a bounded scalar)".into();
    }
    v.to_string()
}

impl Facts {
    fn observe(&mut self, key: Option<&str>, tool: &str, args: &Value, r: &Value, id: &str) {
        if claims::is_historical(r) {
            return;
        }
        let a = args["action"].as_str().unwrap_or("");
        let path = args["path"].as_str();
        let failed =
            r["ok"] == false || r.get("error").is_some() || claims::unverified_execution(r);
        if matches!(tool, "write_file" | "edit_file" | "multi_edit_file")
            || (tool == "browser" && a == "save_response")
        {
            if r["saved_to_disk"] == true || r["execution_status"] == "unknown" {
                if let Some(p) = path {
                    self.files.remove(p);
                    if r["saved_to_disk"] == true && !failed && r["path"] == p {
                        let source = if a == "save_response" && r["source_url"].is_string() {
                            format!(
                                "{id} · response {} · request {}",
                                r["source_url"], r["request_id"]
                            )
                        } else {
                            id.into()
                        };
                        self.saves.insert(p.into(), source);
                    } else {
                        self.saves.remove(p);
                    }
                }
                for command in &mut self.commands {
                    if !command.ends_with("(historical)") {
                        command.push_str(" (historical)");
                    }
                }
            }
            return;
        }
        if matches!(tool, "read_file" | "read_file_window") {
            if let (Some(p), Some(k)) = (path, key) {
                let full = tool == "read_file" || (r["byte_offset"] == 0 && r["eof"] == true);
                let val = r["content"]
                    .as_str()
                    .filter(|_| !failed && r["path"] == p)
                    .map_or_else(
                        || "unverified (read unavailable)".into(),
                        |text| field_fact(k, text, full),
                    );
                self.files.insert(p.to_owned(), format!("{val} [{id}]"));
            }
            return;
        }
        if tool == "run_command"
            && !claims::unverified_execution(r)
            && r["execution_status"] == "completed"
            && r["exit_code"].is_i64()
            && matches!(
                r["command_outcome"].as_str(),
                Some("success" | "nonzero_exit")
            )
        {
            self.commands.push(format!(
                "{} {} · exit {} [{}]",
                args["program"], args["args"], r["exit_code"], id
            ));
            return;
        }
        if tool == "web_fetch" && !claims::unverified_execution(r) && r["status"].is_u64() {
            self.traffic
                .push(format!("{} · HTTP {} [{}]", args["url"], r["status"], id));
        }
        if tool != "browser" {
            return;
        }
        if !matches!(
            a,
            "evaluate" | "snapshot" | "status" | "network" | "console"
        ) {
            self.pending_click = None;
        }
        if failed {
            if a == "evaluate" {
                let reason = r["error"]
                    .as_str()
                    .or(r["execution_status"].as_str())
                    .unwrap_or("unverified");
                self.evaluations.push(format!(
                    "Evaluation unavailable [{id}]: {}",
                    reason.chars().take(240).collect::<String>()
                ));
            }
            if a == "click" {
                self.clicks.push(format!(
                    "Click {} · {} [{}]",
                    args["selector"],
                    r["execution_status"].as_str().unwrap_or("unverified"),
                    id
                ));
            }
            return;
        }
        match a {
            "network" => {
                if let Ok(page) = crate::network_history::request_rows(
                    &r["result"],
                    0,
                    if self.capture_filter.is_some() {
                        usize::MAX
                    } else {
                        128
                    },
                ) {
                    self.limited |= !page["next_offset"].is_null()
                        || page["capture_entries_omitted"].as_u64().unwrap_or(0) > 0
                        || page["ring_entries_omitted"].as_u64().unwrap_or(0) > 0;
                    for row in page["requests"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|v| v["request_observed"] == true && v["url_complete"] == true)
                    {
                        let url = row["url"].as_str().unwrap_or("");
                        let parsed = reqwest::Url::parse(url).ok();
                        let js = parsed.as_ref().is_some_and(|u| {
                            u.path().ends_with(".js") || u.path().ends_with(".mjs")
                        }) || row["mime_type"]
                            .as_str()
                            .is_some_and(|v| v.contains("javascript"));
                        if self.capture_filter.as_ref().is_some_and(|filter| {
                            !parsed.as_ref().is_some_and(|u| filter.accepts(u, row, js))
                        }) {
                            continue;
                        }
                        if self.capture_filter.is_some() && self.traffic.len() >= 128 {
                            self.limited = true;
                            break;
                        }
                        let kind = if js { "script" } else { "other resource" };
                        let status = row["status"]
                            .as_u64()
                            .map_or_else(|| "unverified".into(), |s| s.to_string());
                        self.traffic.push(format!(
                            "{kind} {} · request {} · HTTP {status} [{id}]",
                            row["url"], row["request_id"]
                        ));
                    }
                }
            }
            "click" if r["result"]["clicked"] == true => {
                self.pending_click = Some(self.clicks.len());
                self.clicks.push(format!(
                    "Click {} [{id}] · later state unverified",
                    args["selector"]
                ));
            }
            "evaluate" if r["ok"] == true && r.get("result").is_some() => {
                let value = &r["result"];
                let rendered = value.to_string();
                if rendered.len() > 4096 {
                    self.limited = true;
                    self.evaluations
                        .push(format!("Evaluation result exceeds report limit [{id}]"));
                } else if let Some(i) = self.pending_click.take() {
                    let prefix_len = self.clicks[i].len() - " · later state unverified".len();
                    self.clicks[i].truncate(prefix_len);
                    self.clicks[i].push_str(&format!(
                        "; later evaluation returned {value} [{id}] (temporal observation only)"
                    ));
                } else {
                    self.evaluations
                        .push(format!("Evaluation returned {value} [{id}]"));
                }
            }
            _ => {}
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn read(f: &mut Facts, path: &str, body: &str, id: &str) {
        f.observe(
            Some("BUILD_TAG"),
            "read_file",
            &json!({"path":path}),
            &json!({"path":path,"content":body}),
            id,
        );
    }
    #[test]
    fn standalone_dom_observation_survives_a_prohibition_on_clicks() {
        let root = tempfile::tempdir().unwrap();
        let mut session = crate::session::new(root.path(), "fixture");
        let input =
            json!({"action":"evaluate","expression":"document.querySelector('dialog').open"});
        let result = json!({"ok":true,"result":false});
        session.messages.push(json!({"role":"assistant","tool_calls":[{"id":"dom","function":{"name":"browser","arguments":input.to_string()}}]}));
        let obs = crate::reasoning::observe(1, "browser", &result);
        let id = obs.id.clone();
        session.observations.push(obs);
        session
            .messages
            .push(json!({"role":"tool","tool_call_id":"dom","content":result.to_string()}));
        for prompt in [
            "Return whether the dialog is open. Cite evidence. Do not click.",
            "Report the observed value.",
        ] {
            let request = Request::parse(prompt).unwrap_or_default();
            let report = request.render(&session, 0).unwrap();
            assert!(report.contains("false") && report.contains(&id), "{report}");
            assert!(!report.contains("Click"), "{report}");
            assert!(!request.factual_answer(prompt));
            assert!(request.render(&session, 1).is_none());
        }
    }

    #[test]
    fn metadata_claims_bind_tool_full_input_pointer_value_and_turn() {
        let root = tempfile::tempdir().unwrap();
        let mut session = crate::session::new(root.path(), "fixture");
        let input = json!({"path":"sizes.txt"});
        let result = json!({"bytes":17});
        session.messages.push(json!({"role":"assistant","tool_calls":[{"id":"size","function":{"name":"file_info","arguments":input.to_string()}}]}));
        let observation = crate::reasoning::observe(1, "file_info", &result);
        let claim = json!({"id":observation.id,"tool":"file_info","input":input,"pointer":"/bytes","equals":17});
        session.observations.push(observation);
        session
            .messages
            .push(json!({"role":"tool","tool_call_id":"size","content":result.to_string()}));
        let render = |c: &Value, start| {
            checked_claims(
                &session,
                start,
                &json!({"blue_dragon_claims":[c]}).to_string(),
            )
            .unwrap()
        };
        assert!(render(&claim, 0).contains("/bytes = 17"));
        assert!(render(&claim, 1).contains("unverified"));
        for (prop, value) in [
            ("tool", json!("read_file")),
            ("input", json!({"path":"other.txt"})),
            ("pointer", json!("/size")),
            ("equals", json!(18)),
            ("id", json!("invented")),
        ] {
            let mut wrong = claim.clone();
            wrong[prop] = value;
            assert!(render(&wrong, 0).contains("unverified"));
        }
    }

    #[test]
    fn exported_constants_require_a_literal_initializer() {
        assert_eq!(
            field_fact("QA_MARKER", "export const QA_MARKER = 'QA-123';", true),
            r#""QA-123""#
        );
        for source in [
            "export const QA_MARKER = make();",
            "const s = \"export const QA_MARKER = 'false';\";",
        ] {
            assert!(field_fact("QA_MARKER", source, true).starts_with("unverified"));
        }
        let prompt = "Report the exact QA_MARKER assignment and expected amount.";
        assert!(!Request::parse(prompt).unwrap().factual_answer(prompt));
    }

    #[test]
    fn unknown_field_questions_preserve_the_comparison_answer() {
        let prompt = "Read tasks.json and done.json from this workspace. Tell me which task became ready in done.json and which exact field caused that change. Cite the evidence ID for each file read. Do not edit any files.";
        assert!(Request::parse(prompt).is_none());
        assert!(Request::parse("Read both files and report what key changed.").is_none());
        assert_eq!(Request::parse("Read the file and report field caused.").unwrap().field.as_deref(), Some("caused"));
    }

    #[test]
    fn independent_file_outcomes_and_coverage() {
        let mut f = Facts::default();
        read(&mut f, "ok.js", "// BUILD_TAG=alpha", "E1");
        read(&mut f, "absent.js", "console.log('alpha')", "E2");
        f.observe(Some("BUILD_TAG"),"read_file_window",&json!({"path":"partial.js"}),&json!({"path":"partial.js","content":"prefix","byte_offset":0,"end_byte_offset":6,"eof":false}),"E3");
        f.observe(
            Some("BUILD_TAG"),
            "read_file",
            &json!({"path":"blocked.js"}),
            &json!({"ok":false,"error":"missing"}),
            "E4",
        );
        assert!(f.files["ok.js"].contains("alpha"));
        assert!(f.files["absent.js"].contains("absent"));
        assert!(f.files["partial.js"].contains("unverified"));
        assert!(f.files["blocked.js"].contains("unverified"));
    }
    #[test]
    fn only_explicitly_named_older_captures_supply_historical_statuses() {
        let root = tempfile::tempdir().unwrap();
        let mut session = crate::session::new(root.path(), "fixture");
        let input = json!({"action":"network"});
        let result = json!({"ok":true,"result":{"entries":[
            {"event":"request","request_id":"favicon","url":"https://test/favicon.ico"},
            {"event":"response","request_id":"favicon","url":"https://test/favicon.ico","status":404},
            {"event":"request","request_id":"success","url":"https://test/not-missing.js"},
            {"event":"response","request_id":"success","url":"https://test/not-missing.js","status":200},
            {"event":"request","request_id":"r1","url":"https://test/missing.js?v=1"},
            {"event":"response","request_id":"r1","url":"https://test/missing.js?v=1","status":404,"mime_type":"text/html"}
        ]}});
        session.messages.push(json!({"role":"assistant","tool_calls":[{"id":"capture","function":{"name":"browser","arguments":input.to_string()}}]}));
        let obs = crate::reasoning::observe(1, "browser", &result);
        let id = obs.id.clone();
        session.observations.push(obs);
        session
            .messages
            .push(json!({"role":"tool","tool_call_id":"capture","content":result.to_string()}));
        let prompt = "Report each JavaScript HTTP status";
        assert!(Request::parse(prompt)
            .unwrap()
            .render(&session, 1)
            .unwrap()
            .contains("unverified"));
        let named = Request::parse(&format!("{prompt} from {id}"))
            .unwrap()
            .render(&session, 1)
            .unwrap();
        assert!(
            named.contains("404") && named.contains("historical capture") && named.contains(&id),
            "{named}"
        );
        for target in ["missing.js", "the failed JavaScript request"] {
            let prompt = format!("Using only the retained capture {id}, report the HTTP status and request ID for {target} in one row. Do not open the browser, reload, or read files.");
            let view = Request::parse(&prompt)
                .unwrap()
                .render(&session, 1)
                .unwrap();
            assert_eq!(view.lines().count(), 1, "{view}");
            assert!(
                view.contains("r1") && view.contains("404") && view.contains(&id),
                "{view}"
            );
        }
        let absent = Request::parse(&format!("Report HTTP status for absent.js from {id}"))
            .unwrap()
            .render(&session, 1)
            .unwrap();
        assert!(absent.contains("unverified") && !absent.contains("404"));
    }

    #[test]
    fn status_is_bound_to_request_identity() {
        let mut f = Facts::default();
        f.observe(
            None,
            "browser",
            &json!({"action":"network"}),
            &json!({"ok":true,"result":{"entries":[
            {"event":"request","request_id":"1","url":"https://test/a.js"},
            {"event":"request","request_id":"2","url":"https://test/b.js"},
            {"event":"response","request_id":"2","url":"https://test/b.js","status":404},
            {"event":"response","request_id":"1","url":"https://test/a.js","status":200}]}}),
            "E5",
        );
        assert!(f
            .traffic
            .iter()
            .any(|line| line.contains("a.js") && line.contains("200") && !line.contains("404")));
        assert!(f
            .traffic
            .iter()
            .any(|line| line.contains("b.js") && line.contains("404")));
    }
    #[test]
    fn only_later_observation_can_describe_post_click_state() {
        let mut f = Facts::default();
        let see = |f: &mut Facts, id: &str| {
            f.observe(
                None,
                "browser",
                &json!({"action":"evaluate"}),
                &json!({"ok":true,"result":{"dialogOpen":true}}),
                id,
            )
        };
        see(&mut f, "E1");
        f.observe(
            None,
            "browser",
            &json!({"action":"click","selector":"button"}),
            &json!({"ok":true,"result":{"clicked":true}}),
            "E2",
        );
        assert!(f.clicks.last().unwrap().contains("unverified"));
        see(&mut f, "E3");
        assert!(f.clicks.last().unwrap().contains("E3"));
        assert!(!f.clicks.last().unwrap().contains("E1"));
    }
    #[test]
    fn later_edit_invalidates_previous_test_evidence() {
        let mut f = Facts::default();
        let run = |f: &mut Facts, id: &str| {
            f.observe(
                None,
                "run_command",
                &json!({"program":"node","args":["check.js"]}),
                &json!({"execution_status":"completed","exit_code":0,"command_outcome":"success"}),
                id,
            )
        };
        run(&mut f, "E1");
        f.observe(
            None,
            "edit_file",
            &json!({"path":"checkout.js"}),
            &json!({"saved_to_disk":true}),
            "E2",
        );
        assert!(f.commands[0].contains("historical"));
        run(&mut f, "E3");
        assert!(!f.commands[1].contains("historical"));
    }
}
