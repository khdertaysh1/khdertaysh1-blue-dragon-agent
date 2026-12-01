//! Turn-local evidence and the bounded transition to a completion review.
use crate::intelligence::checks::Contract;
use crate::reasoning::claims;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// A bounded, turn-local index into native tool results. A receipt records a
/// tool effect or an observation, never the truth of a model's interpretation.
#[derive(Debug, Default, Serialize, Deserialize)]
struct FileProgress {
    saved: Option<String>,
    read: Option<String>,
    #[serde(default)]
    full_read: bool,
    read_range: Option<[u64; 2]>,
    search: Option<Value>,
    last_problem: Option<Value>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Mission {
    pub turn_message_index: usize,
    #[serde(default)]
    files: std::collections::BTreeMap<String, FileProgress>,
    #[serde(default)]
    file_index_limited: bool,
    #[serde(default)]
    registration_evidence: Option<String>,
    declaration: Option<usize>,
    latest_proofs: Vec<Option<String>>,
    pub checks_met_since_step: Option<usize>,
    pub last_command_attempt: Option<Value>,
    #[serde(default)]
    command_runs: Vec<Vec<Value>>,
    pub latest_step: usize,
    #[serde(default)]
    completion_review_started: bool,
    #[serde(default)]
    reviewed_readback: bool,
}

impl Mission {
    pub fn new(turn_message_index: usize) -> Self {
        Self {
            turn_message_index,
            ..Self::default()
        }
    }

    fn observe_file(&mut self, tool: &str, args: &Value, result: &Value, id: &str) {
        let save = matches!(tool, "write_file" | "edit_file" | "multi_edit_file")
            || (tool == "browser" && args["action"] == "save_response");
        if !save && !matches!(tool, "read_file" | "read_file_window" | "search_file") {
            return;
        }
        let Some(path) = args["path"].as_str().filter(|p| !p.is_empty()) else {
            return;
        };
        if path.len() > 1024 || (self.files.len() >= 64 && !self.files.contains_key(path)) {
            self.file_index_limited = true;
            return;
        }
        let record = self.files.entry(path.to_owned()).or_default();
        if result["ok"] == false
            || result.get("error").is_some()
            || claims::unverified_execution(result)
        {
            record.last_problem =
                Some(json!({"tool":tool,"id":id,"status":result["execution_status"]}));
            return;
        }
        if record
            .last_problem
            .as_ref()
            .is_some_and(|problem| problem["tool"] == tool)
        {
            record.last_problem = None;
        }
        if save && result["saved_to_disk"] == true {
            *record = FileProgress {
                saved: Some(id.into()),
                ..Default::default()
            };
        } else if matches!(tool, "read_file" | "read_file_window") && result["content"].is_string()
        {
            record.read = Some(id.into());
            record.full_read =
                tool == "read_file" || (result["byte_offset"] == 0 && result["eof"] == true);
            record.read_range = result["byte_offset"]
                .as_u64()
                .zip(result["end_byte_offset"].as_u64())
                .map(|(a, b)| [a, b]);
        } else if tool == "search_file" {
            if let Some(matches) = result["matches"].as_array() {
                record.search = Some(json!({"id":id,"matches_in_this_result":matches.len(),
                    "from":result["byte_offset"],"end":result["scanned_end_byte_offset"],"whole_file_searched":result["whole_file_searched"]}));
            }
        }
    }

    /// Diagnose a direct Node entry point that disagrees with a native save
    /// receipt. Do not rewrite the requested command or search outside this turn.
    pub fn saved_script_mismatch(
        &self,
        args: &Value,
        is_file: impl Fn(&str) -> bool,
    ) -> Option<Value> {
        let path = Self::node_script(args)?;
        if is_file(path) {
            return None;
        }
        let basename = std::path::Path::new(path).file_name()?;
        let candidates: Vec<_> = self
            .files
            .iter()
            .filter_map(|(saved, record)| {
                let id = record.saved.as_ref()?;
                (std::path::Path::new(saved).file_name() == Some(basename) && is_file(saved))
                    .then(|| json!({"path":saved,"save_evidence":id}))
            })
            .collect();
        if candidates.is_empty() {
            return None;
        }
        Some(
            json!({"ok":false,"execution_status":"not_executed","category":"test_script_path_mismatch",
            "requested_path":path,"saved_candidates":candidates,
            "error":"Node resolves its script from the workspace root. The requested path is missing. Use the intended saved path when declaring and running the exact test command; do not create another copy."}),
        )
    }

    pub fn node_script(args: &Value) -> Option<&str> {
        if args["program"] != "node" {
            return None;
        }
        let argv = args["args"].as_array()?;
        let first = argv.first()?.as_str()?;
        let path = if first == "--" {
            argv.get(1)?.as_str()?
        } else {
            first
        };
        (!path.starts_with('-')
            && matches!(
                std::path::Path::new(path).extension()?.to_str()?,
                "js" | "mjs" | "cjs"
            ))
        .then_some(path)
    }

    pub fn progress(&self, limit: usize) -> Value {
        let files = self
            .files
            .iter()
            .take(limit)
            .collect::<std::collections::BTreeMap<_, _>>();
        json!({"files":files,"file_index_partial":self.file_index_limited || files.len()<self.files.len(),
               "registration":self.registration_evidence,"checks_met_since_step":self.checks_met_since_step,
               "latest_matching_ids":self.latest_proofs})
    }

    pub fn observe(
        &mut self,
        step: usize,
        contract: &Contract,
        fingerprint: Option<&str>,
        tool: &str,
        args: &Value,
        result: &Value,
    ) {
        self.latest_step = step;
        if self.declaration != Some(contract.declared_at) {
            self.declaration = Some(contract.declared_at);
            self.latest_proofs = vec![None; contract.checks.len()];
            self.checks_met_since_step = None;
            self.command_runs.clear();
            self.reviewed_readback = false;
            self.registration_evidence = None;
            self.completion_review_started = false;
        }
        self.command_runs
            .resize_with(contract.checks.len(), Vec::new);
        let id = result["evidence_id"].as_str();
        let native = id.is_some() && !claims::is_historical(result);
        if let Some(id) = id.filter(|_| native) {
            self.observe_file(tool, args, result, id);
            if tool == "set_task_checks" && result["ok"] == true {
                self.registration_evidence = Some(id.to_owned());
            }
        }
        if native && tool == "run_command" {
            let exit = result["exit_code"].as_i64().filter(|_| {
                result["execution_status"] == "completed"
                    && matches!(
                        result["command_outcome"].as_str(),
                        Some("success" | "nonzero_exit")
                    )
                    && !claims::unverified_execution(result)
            });
            self.last_command_attempt = Some(json!({"step":step,"evidence_id":id,
                "outcome":result["command_outcome"],"exit_code":exit,"execution_confirmed":exit.is_some()}));
            if let Some(attempt) = self.last_command_attempt.as_mut() {
                if let Some(stdout) = result["stdout"]
                    .as_str()
                    .filter(|s| exit.is_some() && !s.is_empty())
                {
                    attempt["stdout_excerpt"] = json!(crate::reasoning::context::clip(stdout, 512));
                }
                if args["program"] == "node" && exit.is_some_and(|n| n != 0) {
                    let stderr = result["stderr"].as_str().unwrap_or("");
                    if stderr.contains("ERR_MODULE_NOT_FOUND")
                        || stderr.contains("code: 'MODULE_NOT_FOUND'")
                    {
                        attempt["module_load_failed"] = json!(true);
                    } else if stderr.lines().any(|l| {
                        l.starts_with("ReferenceError: document is not defined")
                            || l.starts_with(
                                "SyntaxError: Cannot use import statement outside a module",
                            )
                    }) {
                        attempt["test_setup_failed"] = json!(true);
                    } else if stderr.contains("AssertionError [ERR_ASSERTION]") {
                        attempt["assertion_failed"] = json!(true);
                    }
                }
            }
        }
        for (i, criterion) in contract.checks.iter().enumerate() {
            if native && tool == criterion.tool && *args == criterion.arguments {
                if tool == "run_command" {
                    let runs = &mut self.command_runs[i];
                    // Retain the baseline and the seven latest attempts.
                    if runs.len() == 8 {
                        runs.remove(1);
                    }
                    if let Some(attempt) = &self.last_command_attempt {
                        runs.push(attempt.clone());
                    }
                }
                // A contradictory rerun must supersede an earlier successful proof.
                self.latest_proofs[i] = id
                    .filter(|id| {
                        contract.observations[i]
                            .as_ref()
                            .is_some_and(|p| p.evidence_id == *id)
                    })
                    .map(str::to_owned);
            }
        }
        let met = !contract.checks.is_empty()
            && self
                .latest_proofs
                .iter()
                .zip(&contract.observations)
                .all(|(id, proof)| {
                    proof.as_ref().is_some_and(|p| {
                        id.as_deref() == Some(p.evidence_id.as_str())
                            && fingerprint == Some(p.workspace_fingerprint.as_str())
                    })
                });
        if met {
            self.checks_met_since_step.get_or_insert(step);
        } else {
            self.checks_met_since_step = None;
        }
    }

    /// Revisit a tool-free review once after its outstanding disk read arrives.
    /// Repeated reads of the same completed work do not reopen this decision.
    pub fn review_saved_changes(&mut self) -> bool {
        if !self.completion_review_started
            || self.reviewed_readback
            || self.checks_met_since_step.is_none()
        {
            return false;
        }
        let mut saved = self
            .files
            .values()
            .filter(|file| file.saved.is_some())
            .peekable();
        if self.file_index_limited
            || saved.peek().is_none()
            || !saved.all(|file| file.full_read && file.last_problem.is_none())
        {
            return false;
        }
        self.reviewed_readback = true;
        true
    }

    pub fn registration_id(&self) -> Option<&str> {
        self.registration_evidence.as_deref()
    }

    pub fn begin_completion_review(&mut self, saved_body_read: bool) -> bool {
        if self.completion_review_started
            || (self.checks_met_since_step.is_none() && !saved_body_read)
        {
            return false;
        }
        self.completion_review_started = true;
        true
    }

    pub fn recorded_run(&self, id: &Value) -> bool {
        id.is_string()
            && self
                .command_runs
                .iter()
                .flatten()
                .any(|r| &r["evidence_id"] == id)
    }

    /// A replacement declaration starts its own baseline. An exploratory run
    /// with different arguments cannot satisfy an unexecuted criterion.
    pub fn baseline_edit_blocker(
        &self,
        contract: &Contract,
        require_failure: bool,
        verify_values: bool,
    ) -> Option<Value> {
        let mut pending = Vec::new();
        let mut observed = 0;
        let mut failed = false;
        for (i, criterion) in contract
            .checks
            .iter()
            .enumerate()
            .filter(|(_, c)| c.tool == "run_command")
        {
            let last = self.command_runs.get(i).and_then(|runs| runs.last());
            if let Some(run) = last.filter(|r| {
                self.declaration == Some(contract.declared_at)
                    && r["execution_confirmed"] == true
                    && (!(require_failure || verify_values)
                        || (r["module_load_failed"] != true && r["test_setup_failed"] != true))
            }) {
                observed += 1;
                failed |= run["outcome"] == "nonzero_exit";
            } else {
                pending.push(&criterion.label);
            }
        }
        let reason = if !pending.is_empty() || observed == 0 {
            "The requested baseline is incomplete. Register runnable commands, preserve all requested cases, then execute each exact command on the original source."
        } else if require_failure && !failed {
            "All baseline commands exited zero. If a defect remains, register an assertion that exits nonzero for its wrong value and run it before editing. If all required behavior already passes, report that result."
        } else {
            return None;
        };
        Some(
            json!({"ok":false,"execution_status":"not_executed","category":"baseline_checks_pending","pending":pending,"error":reason}),
        )
    }

    pub fn last_run_is(&self, index: usize, id: &Value) -> bool {
        self.command_runs
            .get(index)
            .and_then(|rows| rows.last())
            .is_some_and(|r| &r["evidence_id"] == id)
    }

    pub fn command_receipt(&self, contract: &Contract, arabic: bool) -> String {
        let mut lines = Vec::new();
        for (i, check) in contract
            .checks
            .iter()
            .enumerate()
            .filter(|(_, c)| c.tool == "run_command")
        {
            let runs = self
                .command_runs
                .get(i)
                .into_iter()
                .flatten()
                .map(|r| {
                    let exit = r["exit_code"]
                        .as_i64()
                        .map(|n| format!("exit {n}"))
                        .unwrap_or_else(|| r["outcome"].as_str().unwrap_or("unknown").to_owned());
                    let mut line = format!("{} ({exit})", r["evidence_id"].as_str().unwrap_or("?"));
                    if r["module_load_failed"] == true || r["test_setup_failed"] == true {
                        line.push_str(" (test setup failed)");
                    } else if r["assertion_failed"] == true {
                        line.push_str(" (assertion failed)");
                    }
                    if r["stdout_excerpt"].is_string() {
                        line.push_str(&format!(" stdout={}", r["stdout_excerpt"]));
                    }
                    line
                })
                .collect::<Vec<_>>();
            let outcomes = if !runs.is_empty() {
                runs.join(", ")
            } else if arabic {
                "لا توجد محاولة مطابقة موثّقة".into()
            } else {
                "no matching attempt recorded".into()
            };
            lines.push(format!(
                "{} {} — {outcomes}",
                check.arguments["program"], check.arguments["args"]
            ));
        }
        lines.join("\n")
    }

    pub fn report(&self) -> Value {
        json!({"mode":"completion_review","task_progress":self.progress(64),"completion_review_started":self.completion_review_started,"turn_message_index":self.turn_message_index,
            "latest_tool_step":self.latest_step,"declared_criteria":self.latest_proofs.len(),
            "declared_check_state":if self.latest_proofs.is_empty() {"not_declared"} else if self.checks_met_since_step.is_some() {"observed"} else {"unverified"},
            "checks_met_since_step":self.checks_met_since_step,"last_matching_evidence_ids":self.latest_proofs,
            "command_attempts_by_criterion":self.command_runs,"last_command_attempt":self.last_command_attempt,
            "limits":"Historical observations at tool dispatch. Declared checks cover bounded native metadata. Command execution, successful exit, and delivery of the user's whole request are distinct. A completion review can finish with an answer or return to remaining work."})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::intelligence::checks::Proof;

    #[test]
    fn item_progress_survives_restore_and_separates_saved_partial_missing_and_failed() {
        let mut m = Mission::new(4);
        let contract = Contract::default();
        for (i,(tool, path, result)) in [
            ("write_file","a.js",json!({"saved_to_disk":true})),
            ("read_file_window","a.js",json!({"content":"abc","byte_offset":0,"end_byte_offset":3,"eof":false})),
            ("search_file","b.js",json!({"matches":[],"byte_offset":0,"scanned_end_byte_offset":8,"whole_file_searched":true})),
            ("read_file","c.js",json!({"ok":false,"execution_status":"not_executed"})),
            ("read_file","c.js",json!({"cached_result":true,"content":"old"})),
        ].into_iter().enumerate() {
            let mut result=result;
            result["evidence_id"]=json!(format!("E{i}"));
            m.observe(i+1,&contract,None,tool,&json!({"path":path}),&result);
        }
        let restored: Mission = serde_json::from_value(serde_json::to_value(&m).unwrap()).unwrap();
        let report = restored.progress(8);
        assert_eq!(report["files"]["a.js"]["saved"], "E0");
        assert_eq!(report["files"]["a.js"]["full_read"], false);
        assert_eq!(report["files"]["a.js"]["read_range"], json!([0, 3]));
        assert_eq!(
            report["files"]["b.js"]["search"]["matches_in_this_result"],
            0
        );
        assert_eq!(
            report["files"]["b.js"]["search"]["whole_file_searched"],
            true
        );
        assert_eq!(report["files"]["c.js"]["last_problem"]["id"], "E3");
        assert!(report["files"]["c.js"]["read"].is_null());
        assert_eq!(restored.progress(1)["file_index_partial"], true);
        m.observe(
            6,
            &contract,
            None,
            "edit_file",
            &json!({"path":"a.js"}),
            &json!({"evidence_id":"E5","saved_to_disk":true}),
        );
        assert!(m.progress(8)["files"]["a.js"]["read"].is_null());
    }

    #[test]
    fn unknown_denied_and_historical_results_do_not_confirm_execution() {
        let args = json!({"program":"cargo","args":["test"]});
        let contract = Contract::default();
        for status in ["unknown", "not_executed", "cancelled"] {
            let mut mission = Mission::new(10);
            let r = json!({"evidence_id":"E11","execution_status":status,
                "command_outcome":"cancelled","exit_code":0});
            mission.observe(1, &contract, None, "run_command", &args, &r);
            let attempt = mission.last_command_attempt.as_ref().unwrap();
            assert_eq!(attempt["execution_confirmed"], false);
            assert!(attempt["exit_code"].is_null());
        }
        let mut mission = Mission::new(10);
        let cached = json!({"evidence_id":"E3","cached_result":true,"execution_status":"completed",
            "command_outcome":"success","exit_code":0});
        mission.observe(1, &contract, None, "run_command", &args, &cached);
        assert!(mission.last_command_attempt.is_none());
    }

    #[test]
    fn setup_failure_is_reported_without_authorizing_a_source_fix() {
        let args = json!({"program":"node","args":["trial/test.mjs"]});
        let mut contract = Contract::default();
        contract.declare(&json!({"checks":[{"label":"regression","tool":"run_command","arguments":args,"field":"/exit_code","equals":0}]}),1).unwrap();
        let mut mission = Mission::new(0);
        for (stderr, field) in [
            (
                "Error: Cannot find module; code: 'MODULE_NOT_FOUND'",
                "module_load_failed",
            ),
            (
                "ReferenceError: document is not defined",
                "test_setup_failed",
            ),
        ] {
            let failure = json!({"ok":false,"evidence_id":"E2","execution_status":"completed","command_outcome":"nonzero_exit","exit_code":1,"stderr":stderr});
            mission.observe(2, &contract, None, "run_command", &args, &failure);
            assert_eq!(
                mission.report()["command_attempts_by_criterion"][0][0][field],
                true
            );
            assert!(mission
                .baseline_edit_blocker(&contract, true, false)
                .is_some());
            let diagnostic = json!({"program":"node","args":["other.mjs"]});
            mission.observe(3, &contract, None, "run_command", &diagnostic, &failure);
            assert_eq!(mission.report()["last_command_attempt"][field], true);
            assert_eq!(mission.command_runs[0].len(), 1);
            mission = Mission::new(0);
        }
    }

    #[test]
    fn exact_command_keeps_baseline_and_rerun_across_unrelated_failures() {
        let args = json!({"program":"node","args":["regression.mjs"]});
        let other = json!({"program":"ls","args":["missing"]});
        let mut c = Contract::default();
        c.declare(&json!({"checks":[{"label":"calculator","tool":"run_command","arguments":args,"field":"/exit_code","equals":0}]}),1).unwrap();
        let mut m = Mission::new(0);
        for (step, command, code) in [
            (2, &args, 1),
            (3, &other, 2),
            (4, &args, 0),
            (5, &other, 2),
            (6, &args, 1),
        ] {
            let id = format!("E{step}");
            let r = json!({"ok":code==0,"evidence_id":id,"execution_status":"completed","command_outcome":if code==0 {"success"} else {"nonzero_exit"},"exit_code":code});
            c.observe(
                "run_command",
                command,
                &r,
                Proof {
                    evidence_id: id,
                    message_index: step,
                    workspace_fingerprint: "w".into(),
                    coverage_complete: true,
                },
            );
            m.observe(step, &c, Some("w"), "run_command", command, &r);
            assert_eq!(c.needs_review(Some("w"), false), !(4..=5).contains(&step));
        }
        let m: Mission = serde_json::from_value(serde_json::to_value(m).unwrap()).unwrap();
        let receipt = m.command_receipt(&c, false);
        assert!(receipt.contains("E2 (exit 1), E4 (exit 0), E6 (exit 1)"));
        assert!(!receipt.contains("exit 2"));
    }

    #[test]
    fn failing_rerun_proves_execution_and_revokes_candidate() {
        let args = json!({"program":"cargo","args":["test"]});
        let mut contract = Contract::default();
        contract.declare(&json!({"checks":[{"label":"pass","tool":"run_command","arguments":args,"field":"/exit_code","equals":0}]}), 1).unwrap();
        let mut mission = Mission::new(0);
        let pass = json!({"evidence_id":"E2","execution_status":"completed","command_outcome":"success","exit_code":0});
        contract.observe(
            "run_command",
            &args,
            &pass,
            Proof {
                evidence_id: "E2".into(),
                message_index: 2,
                workspace_fingerprint: "w".into(),
                coverage_complete: true,
            },
        );
        mission.observe(2, &contract, Some("w"), "run_command", &args, &pass);
        assert_eq!(mission.checks_met_since_step, Some(2));
        let fail = json!({"ok":false,"evidence_id":"E3","execution_status":"completed","command_outcome":"nonzero_exit","exit_code":1});
        mission.observe(3, &contract, Some("w"), "run_command", &args, &fail);
        assert_eq!(mission.checks_met_since_step, None);
        assert_eq!(
            mission.report()["last_command_attempt"]["execution_confirmed"],
            true
        );
        assert_eq!(mission.report()["last_command_attempt"]["exit_code"], 1);
        let next = Mission::new(10);
        assert!(next.last_command_attempt.is_none());
        assert_eq!(next.report()["declared_check_state"], "not_declared");
    }
}
