//! Per-turn evidence for a user-requested thumbnail/dialog comparison.
use serde_json::{json, Value};

#[derive(Default)]
pub(crate) struct Review {
    document: Value,
    rows: Vec<Row>,
    active: Option<usize>,
    dialog: Option<String>,
    interrupted: bool,
    last_error: Option<String>,
}

struct Row {
    item: Value,
    read: String,
    click: Option<String>,
    preview: Option<(String, String)>,
    dismiss: Option<String>,
    closed: Option<String>,
}

impl Review {
    pub fn requested(prompt: &str) -> Option<Self> {
        let p = prompt.to_lowercase();
        (p.contains("thumbnail")
            && p.contains("dialog")
            && p.contains("click")
            && (p.contains("close") || p.contains("dismiss"))
            && (p.contains("each") || p.contains("both"))
            && p.contains("once")
            && !["do not click", "don't click", "without clicking"]
                .iter()
                .any(|phrase| p.contains(phrase)))
        .then(Self::default)
    }

    pub fn arguments(&self, args: &Value) -> Value {
        let mut args = args.clone();
        if matches!(args["action"].as_str(), Some("click" | "evaluate"))
            && args.get("frame_selector").is_none()
        {
            let visited: Vec<_> = self
                .rows
                .iter()
                .filter(|r| r.click.is_some())
                .map(|r| &r.item)
                .collect();
            args["gallery_review"] = json!({"document":self.document,"visited":visited});
        }
        args
    }

    pub fn observe(&mut self, prompt: &str, action: &Value, result: &Value, id: &str) {
        if crate::reasoning::claims::is_historical(result) {
            return;
        }
        if result["ok"] != true || crate::reasoning::claims::unverified_execution(result) {
            if let Some(reason) = result["error"].as_str() {
                self.last_error = Some(format!(
                    "{} [{id}]",
                    reason.chars().take(160).collect::<String>()
                ));
            }
            if result["execution_status"] == "unknown" {
                self.interrupted = true;
            }
            return;
        }
        let state = &result["gallery_state"];
        let target = &result["result"]["gallery_target"];
        let doc = match action.as_str() {
            Some("evaluate") => state.get("document"),
            Some("click") => target.get("document"),
            _ => None,
        };
        if matches!(action.as_str(), Some("open" | "navigate" | "close"))
            && !self.document.is_null()
        {
            self.interrupted = true;
        }
        let Some(doc) = doc.filter(|v| v.is_array()) else {
            return;
        };
        if self.document.is_null() {
            self.document = doc.clone();
        }
        if self.document != *doc {
            self.interrupted = true;
        }
        if self.interrupted {
            return;
        }
        if let Some(items) = state["items"].as_array() {
            if self.rows.is_empty() && state["omitted"] == 0 {
                let lower = prompt.to_lowercase();
                let mut named = Vec::new();
                for item in items {
                    let Some(label) = item["label"].as_str().filter(|s| !s.is_empty()) else {
                        continue;
                    };
                    if let Some(order) = lower.find(&label.to_lowercase()) {
                        named.push((order, item.clone()));
                    }
                }
                named.sort_by_key(|(order, _)| *order);
                // Identically labelled controls cannot be assigned to a named case uniquely.
                if named.len() >= 2 && named.windows(2).all(|pair| pair[0].0 != pair[1].0) {
                    self.rows = named
                        .into_iter()
                        .map(|(_, item)| Row {
                            item,
                            read: id.into(),
                            click: None,
                            preview: None,
                            dismiss: None,
                            closed: None,
                        })
                        .collect();
                }
            }
            if let Some(i) = self.active {
                let row = &mut self.rows[i];
                if state["openDialogs"] == 1 && row.dismiss.is_none() {
                    if let (Some(dialog), Some(image)) =
                        (state["dialog"].as_str(), state["preview"].as_str())
                    {
                        self.dialog = Some(dialog.into());
                        row.preview.get_or_insert_with(|| (image.into(), id.into()));
                    }
                }
                if state["openDialogs"] == 0 && row.dismiss.is_some() {
                    row.closed = Some(id.into());
                    self.active = None;
                    self.dialog = None;
                }
            }
        } else if action == "click" && result["result"]["clicked"] == true {
            if let Some(i) = self.rows.iter().position(|r| r.item == target["item"]) {
                self.active = Some(i);
                self.dialog = None;
                self.rows[i].click.get_or_insert_with(|| id.into());
            } else if self
                .dialog
                .as_deref()
                .is_some_and(|d| target["dialog"] == d)
            {
                if let Some(i) = self.active {
                    self.rows[i].dismiss = Some(id.into());
                }
            } else {
                self.active = None;
                self.dialog = None;
            }
        }
    }

    pub fn next(&self) -> Option<Value> {
        if self.interrupted {
            return None;
        }
        let row = self
            .active
            .and_then(|i| self.rows.get(i))
            .or_else(|| self.rows.iter().find(|r| r.click.is_none()))?;
        let next = if row.click.is_none() {
            "click_thumbnail"
        } else if row.preview.is_none() {
            "read_open_preview"
        } else if row.dismiss.is_none() {
            "dismiss_open_dialog"
        } else {
            "verify_closure"
        };
        Some(
            json!({"step": next, "label":row.item["label"], "thumbnail_selector":row.item["selector"], "inventory_evidence":row.read}),
        )
    }

    pub fn report(&self) -> Option<String> {
        if self.rows.is_empty() {
            return None;
        }
        let mut lines = Vec::new();
        for r in &self.rows {
            let thumb = r.item["thumbnail"].as_str().unwrap_or("");
            let comparison = match &r.preview {
                Some((name, _)) if !thumb.is_empty() && name == thumb => "match",
                Some(_) if !thumb.is_empty() => "mismatch",
                _ => "unverified",
            };
            let preview = r
                .preview
                .as_ref()
                .map(|(name, id)| format!("{name} [{id}]"))
                .unwrap_or_else(|| "unverified".into());
            lines.push(format!("{} · thumbnail {} [{}] · click {} · preview {} · {} · dismiss {} · verified closed {}",
                r.item["label"], thumb, r.read,r.click.as_deref().unwrap_or("unverified"),preview,comparison,
                r.dismiss.as_deref().unwrap_or("unverified"),r.closed.as_deref().unwrap_or("unverified")));
        }
        if self.interrupted {
            lines.push("Document or action state became uncertain; subsequent observations were not attributed.".into());
        }
        if !self.complete() {
            if let Some(error) = &self.last_error {
                lines.push(format!("Last tool error: {error}"));
            }
        }
        Some(lines.join("\n"))
    }

    pub fn interrupted(&self) -> bool {
        self.interrupted
    }

    pub fn complete(&self) -> bool {
        !self.interrupted
            && !self.rows.is_empty()
            && self
                .rows
                .iter()
                .all(|r| r.closed.is_some() && r.preview.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn two_controls_with_one_asset_stay_distinct_and_a_new_document_cannot_close_a_row() {
        let prompt = "For each thumbnail, first Blue then Orange, click once, read the dialog preview and close.";
        let mut review = Review::requested(prompt).unwrap();
        let item = |label: &str| json!({"label":label,"selector":format!("#{label}"),"thumbnail":"shared.svg"});
        let mut state = json!({"ok":true,"gallery_state":{"items":[item("Orange"),item("Blue")],"document":["page",1],"omitted":0,"openDialogs":0}});
        review.observe(prompt, &json!("evaluate"), &state, "R1");
        assert_eq!(review.next().unwrap()["label"], "Blue");
        let target = json!({"ok":true,"result":{"clicked":true,"gallery_target":{"document":["page",1],"item":item("Blue")}}});
        review.observe(prompt, &json!("click"), &target, "C1");
        assert_eq!(
            review.arguments(&json!({"action":"click"}))["gallery_review"]["visited"],
            json!([item("Blue")])
        );
        state["gallery_state"]["openDialogs"] = json!(1);
        state["gallery_state"]["preview"] = json!("shared.svg");
        state["gallery_state"]["dialog"] = json!("#dialog");
        review.observe(prompt, &json!("evaluate"), &state, "R2");
        review.observe(prompt,&json!("click"),&json!({"ok":true,"result":{"clicked":true,"gallery_target":{"document":["page",1],"dialog":"#dialog"}}}),"C2");
        state["gallery_state"]["openDialogs"] = json!(0);
        state["gallery_state"]["document"] = json!(["page", 2]);
        review.observe(prompt, &json!("evaluate"), &state, "R3");
        assert!(review.interrupted());
        assert!(!review.complete());
        assert!(!review.report().unwrap().contains("verified closed R3"));
    }
}
