//! Validate literal code in file-evidence reports before showing the final answer.
use crate::session::Session;

pub(crate) fn requested(prompt: &str) -> bool {
    let lower = prompt.to_lowercase();
    [
        "quote",
        "verbatim",
        "exact condition",
        "exact statement",
        "exact changed line",
        "exact saved line",
        "prediction from",
        "اقتب",
        "حرفي",
        "توقع",
    ]
    .iter()
    .any(|term| lower.contains(term))
}

pub(crate) const GUIDE: &str = r#"For each requested literal source line, put SOURCE_LINE followed by a JSON object on its own line, with path, evidence_id and text. Use the exact disk-read path and exact line including indentation. Put calculations and explanations in ordinary prose separately."#;

#[derive(Default)]
pub(crate) struct Checked {
    pub answer: String,
    pub problems: Vec<String>,
}

struct Read {
    id: String,
    path: String,
    body: String,
    starts_at_zero: bool,
    eof: bool,
}

impl Read {
    fn has_line(&self, text: &str) -> bool {
        if text.is_empty() || text.contains(['\r', '\n']) {
            return false;
        }
        self.body
            .split_inclusive('\n')
            .enumerate()
            .any(|(i, line)| {
                let content = line.trim_end_matches('\n');
                (i > 0 || self.starts_at_zero)
                    && (line.ends_with('\n') || self.eof)
                    && content.strip_suffix('\r').unwrap_or(content) == text
            })
    }
}

fn mentions(text: &str, id: &str) -> bool {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| word == id)
}

fn evidence_ids(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| {
            s.len() >= 7 && s.starts_with('E') && s[1..].bytes().all(|b| b.is_ascii_digit())
        })
}

pub(crate) fn check(session: &Session, start: usize, prompt: &str, answer: &str) -> Checked {
    let mut out = Checked {
        answer: answer.to_string(),
        problems: Vec::new(),
    };
    if !requested(prompt) {
        return out;
    }
    let mut reads: Vec<Read> = Vec::new();
    let mut saved = std::collections::BTreeMap::new();
    let mut pending = std::collections::BTreeSet::new();
    for obs in &session.observations {
        let current = obs.message_index > start;
        if !obs.ok
            || !(current || mentions(prompt, &obs.id))
            || !matches!(
                obs.tool.as_str(),
                "read_file"
                    | "read_file_window"
                    | "edit_file"
                    | "multi_edit_file"
                    | "write_file"
                    | "browser"
            )
        {
            continue;
        }
        let Ok((tool, args, r)) = crate::audit::paired_request_for(session, &obs.id) else {
            continue;
        };
        if crate::reasoning::claims::is_historical(&r)
            || crate::reasoning::claims::unverified_execution(&r)
        {
            continue;
        }
        let Some(path) = r["path"].as_str() else {
            continue;
        };
        if current && r["saved_to_disk"] == true {
            if tool == "browser" && args["action"] == "save_response" {
                saved.insert(path.to_owned(), obs.id.clone());
            }
            pending.insert(path.to_owned());
            reads.retain(|s| s.path != path);
        } else if matches!(tool.as_str(), "read_file" | "read_file_window") && args["path"] == path
        {
            if let Some(body) = r["content"].as_str() {
                pending.remove(path);
                reads.push(Read {
                    id: obs.id.clone(),
                    path: path.to_owned(),
                    body: body.to_owned(),
                    starts_at_zero: tool == "read_file" || r["byte_offset"] == 0,
                    eof: tool == "read_file" || r["eof"] == true,
                });
            }
        }
    }
    let lower = prompt.to_lowercase();
    let saved_line = [
        "changed line",
        "saved line",
        "line from a final file read",
        "line from disk",
    ]
    .iter()
    .any(|s| lower.contains(s));
    let per_saved = lower.contains("each saved file") || lower.contains("each downloaded file");
    if reads.is_empty() && pending.is_empty() && !answer.contains("SOURCE_LINE ") {
        return out;
    }
    let exact_line =
        lower.contains("exact source line") || lower.contains("exact line") || saved_line;
    let mut verified = std::collections::BTreeSet::new();
    let mut lines = Vec::new();
    let mut previous = "";
    let mut iter = answer.lines();
    while let Some(line) = iter.next() {
        if let Some(raw) = line.trim_start().strip_prefix("SOURCE_LINE ") {
            let q: serde_json::Value = serde_json::from_str(raw).unwrap_or_default();
            let source = reads
                .iter()
                .find(|s| q["evidence_id"] == s.id.as_str() && q["path"] == s.path.as_str());
            if let Some(s) = source.filter(|s| q["text"].as_str().is_some_and(|t| s.has_line(t))) {
                verified.insert(s.path.clone());
                lines.push(format!("{} [{}] {}", s.path, s.id, q["text"]));
            } else {
                let diagnostic = format!(
                    "Unverified source line (path {}, cited read {}, proposed text {}).",
                    q["path"], q["evidence_id"], q["text"]
                );
                out.problems.push(diagnostic.clone());
                lines.push(diagnostic);
            }
            previous = "";
            continue;
        }
        let mut block = None;
        let mut closed = true;
        if let Some(lang) = line.trim_start().strip_prefix("```") {
            let mut body = Vec::new();
            closed = false;
            for next in iter.by_ref() {
                if next.trim() == "```" {
                    closed = true;
                    break;
                }
                body.push(next);
            }
            if (!matches!(lang.trim(), "" | "js" | "javascript" | "ts" | "typescript")
                && evidence_ids(previous).next().is_none()
                && !previous.to_lowercase().contains("quote"))
                || ["calculation", "example calculation", "الحساب"]
                    .iter()
                    .any(|label| previous.trim().to_lowercase().starts_with(label))
            {
                lines.push(line.to_owned());
                lines.extend(body.into_iter().map(str::to_owned));
                if closed {
                    lines.push("```".into());
                }
                previous = "";
                continue;
            }
            block = Some(body.join("\n"));
        }
        let context = if block.is_some() { previous } else { line };
        let ids = evidence_ids(context).collect::<Vec<_>>();
        // Ignore code bodies when extracting attribution (an import line may itself
        // name another source). Inline filenames used as Markdown labels still count.
        let paths: Vec<_> = context
            .split('`')
            .enumerate()
            .flat_map(|(index, part)| {
                part.split(|c: char| !(c.is_alphanumeric() || "_./-".contains(c)))
                    .filter(move |token| index % 2 == 0 || part == *token)
            })
            .filter(|token| {
                reads.iter().any(|r| r.path == *token)
                    || [".js", ".mjs", ".ts", ".py", ".rs"]
                        .iter()
                        .any(|ext| token.ends_with(ext))
            })
            .collect();
        let binding = !ids.is_empty() || !paths.is_empty();
        let quote_label = context.to_lowercase();
        let declared = quote_label.contains("quote")
            || quote_label.contains("excerpt")
            || quote_label.trim_start().starts_with("code:")
            || quote_label.trim_start().starts_with("the file ")
            || quote_label.trim_start().starts_with("the source ");
        let candidates: Vec<_> = reads
            .iter()
            .filter(|s| {
                (ids.is_empty() || (ids.len() == 1 && ids[0] == s.id))
                    && (paths.is_empty() || paths.iter().all(|p| *p == s.path))
            })
            .collect();
        let snippets: Vec<_> = if let Some(body) = &block {
            vec![body.as_str()]
        } else if declared || !paths.is_empty() || line.trim_start().starts_with('`') || saved_line
        {
            line.split('`')
                .skip(1)
                .step_by(2)
                .filter(|s| {
                    !paths.contains(s)
                        && !ids.contains(s)
                        && (declared || s.contains(['(', '=', ';']))
                })
                .collect()
        } else {
            vec![]
        };
        let mut citations = std::collections::BTreeSet::new();
        let mut bad = None;
        for snippet in snippets {
            let hit = candidates.iter().find(|s| {
                if exact_line && !snippet.contains('\n') {
                    s.has_line(snippet)
                } else {
                    s.body.contains(snippet)
                }
            });
            if let Some(s) = hit.filter(|_| {
                closed && (binding || candidates.iter().all(|r| r.path == candidates[0].path))
            }) {
                citations.insert((s.path.as_str(), s.id.as_str()));
                if s.has_line(snippet) {
                    verified.insert(s.path.clone());
                }
            } else {
                bad = Some(snippet);
                break;
            }
        }
        if let Some(text) = bad {
            let refs = if binding {
                format!("{} {}", paths.join(", "), ids.join(", "))
                    .trim()
                    .to_owned()
            } else {
                "no unambiguous source citation".to_owned()
            };
            let diagnostic = format!(
                "Unverified source quotation ({refs}): {:?}",
                text.chars().take(240).collect::<String>()
            );
            out.problems.push(diagnostic.clone());
            lines.push(diagnostic);
        } else {
            lines.push(line.to_owned());
            if let Some(body) = block {
                lines.push(body);
                if closed {
                    lines.push("```".into());
                }
            }
            for (path, id) in citations {
                if !paths.contains(&path) || !ids.contains(&id) {
                    lines.push(format!("Source: {path} [{id}]"));
                }
            }
        }
        previous = line;
    }
    for path in pending.iter().filter(|_| saved_line) {
        out.problems
            .push(format!("Missing post-edit read for {path}"));
    }
    if per_saved {
        for (path, save_id) in &saved {
            if verified.contains(path) {
                continue;
            }
            let ids = reads
                .iter()
                .filter(|r| &r.path == path)
                .map(|r| r.id.as_str())
                .collect::<Vec<_>>();
            let read = if ids.is_empty() {
                "unavailable".to_owned()
            } else {
                ids.join(", ")
            };
            out.problems.push(format!(
                "Missing verified source line for {path} (save [{save_id}], disk read {read})."
            ));
        }
    }
    for issue in &out.problems {
        if !lines.contains(issue) {
            lines.push(issue.clone());
        }
    }
    out.answer = lines.join("\n");
    out
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn structured_lines_bind_path_evidence_and_complete_line_and_require_each_saved_file() {
        let root = tempfile::tempdir().unwrap();
        let mut s = crate::session::new(root.path(), "fixture");
        let mut record = |tool: &str, args: serde_json::Value, result: serde_json::Value| {
            let call = format!("c{}", s.messages.len());
            s.messages.push(json!({"role":"assistant","tool_calls":[{"id":call,"function":{"name":tool,"arguments":args.to_string()}}]}));
            let obs = crate::reasoning::observe(s.messages.len(), tool, &result);
            let id = obs.id.clone();
            s.observations.push(obs);
            s.messages
                .push(json!({"role":"tool","tool_call_id":call,"content":result.to_string()}));
            id
        };
        for path in ["checkout.js", "rates.js"] {
            record(
                "browser",
                json!({"action":"save_response","path":path}),
                json!({"ok":true,"saved_to_disk":true,"path":path}),
            );
        }
        let a = record(
            "read_file_window",
            json!({"path":"checkout.js"}),
            json!({"path":"checkout.js","content":"part();\n  due();\ntail", "byte_offset":5,"eof":false}),
        );
        let b = record(
            "read_file",
            json!({"path":"rates.js"}),
            json!({"path":"rates.js","content":"zero();\r\n"}),
        );
        let line = |path: &str, id: &str, text: &str| {
            format!(
                "SOURCE_LINE {}",
                json!({"path":path,"evidence_id":id,"text":text})
            )
        };
        let prompt = "Quote one exact source line from each saved file.";
        let good = line("rates.js", &b, "zero();");
        let render = |id: &str, text: &str| {
            check(
                &s,
                0,
                prompt,
                &format!(
                    "{}\n{good}\nCalculation: `Math.round(100 * 0.9)`.",
                    line("checkout.js", id, text)
                ),
            )
        };
        assert!(render(&a, "  due();").problems.is_empty());
        for (id, text) in [
            (&b, "zero();"),
            (&a, "zero();"),
            (&a, "part();"),
            (&a, "tail"),
            (&a, "due();"),
        ] {
            let report = render(id, text);
            assert_eq!(report.problems.len(), 2, "{:?}", report.problems);
            assert!(report.answer.contains(&format!("rates.js [{b}]")));
            assert!(report.answer.contains("Math.round"));
        }
    }

    #[test]
    fn cited_capture_controls_code_quote_even_in_a_later_browser_turn() {
        let root = tempfile::tempdir().unwrap();
        let mut s = crate::session::new(root.path(), "fixture");
        let args = json!({"path":"entry.js"});
        let body = json!({"path":"entry.js","content":"if(hash!=='#pricing'){window.location.replace('#pricing');}"});
        s.messages.push(json!({"role":"assistant","tool_calls":[{"id":"disk","type":"function","function":{"name":"read_file","arguments":args.to_string()}}]}));
        let mut obs = crate::reasoning::observe(s.messages.len(), "read_file", &body);
        let prompt = format!("Check the prediction from {}", obs.id);
        obs.request_sha256 = Some(crate::intelligence::code::hash(args.to_string().as_bytes()));
        s.observations.push(obs);
        s.messages
            .push(json!({"role":"tool","tool_call_id":"disk","content":body.to_string()}));
        assert!(check(
            &s,
            10,
            &prompt,
            "Code: `window.location.replace('#pricing');`"
        )
        .problems
        .is_empty());
        assert!(
            check(
                &s,
                10,
                &prompt,
                "```javascript\nhistory.replaceState(null, '', '#pricing');\n```"
            )
            .problems
            .len()
                == 1
        );
        assert!(
            check(&s, 10, "Write an example", "`history.replaceState()`")
                .problems
                .is_empty()
        );
    }
}
