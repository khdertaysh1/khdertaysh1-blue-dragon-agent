use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Plan {
    pub steps: Vec<Step>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Step {
    pub title: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub blocker: String,
}
impl Plan {
    pub fn replace_from_turn(
        &mut self,
        steps: Vec<Step>,
        observations: &[crate::reasoning::Observation],
        turn_start: usize,
    ) -> Result<()> {
        for step in &steps {
            for id in &step.evidence_ids {
                let carried = self.steps.iter().any(|old| {
                    old.title == step.title
                        && old.status == step.status
                        && old.blocker == step.blocker
                        && old.evidence_ids.contains(id)
                });
                if !carried
                    && !observations
                        .iter()
                        .any(|o| &o.id == id && o.message_index >= turn_start)
                {
                    bail!("Plan references evidence outside the current request: {id}");
                }
            }
        }
        self.replace(steps)
    }

    pub fn replace(&mut self, steps: Vec<Step>) -> Result<()> {
        if steps.len() > 20
            || steps.iter().any(|s| {
                s.title.trim().is_empty()
                    || s.title.len() > 500
                    || s.evidence_ids.len() > 8
                    || s.blocker.len() > 500
                    || (s.status == "blocked") == s.blocker.trim().is_empty()
                    || !matches!(
                        s.status.as_str(),
                        "pending" | "in_progress" | "completed" | "blocked"
                    )
            })
        {
            bail!(
                "Invalid plan: at most 20 titled steps with pending/in_progress/completed/blocked status; blocked steps need a reason"
            );
        }
        if steps.iter().filter(|s| s.status == "in_progress").count() > 1 {
            bail!("Only one plan step can be in progress");
        }
        self.steps = steps;
        Ok(())
    }
    pub fn display(&self) -> String {
        if self.steps.is_empty() {
            return "No task plan yet.".into();
        }
        self.steps
            .iter()
            .enumerate()
            .map(|(i, s)| format!("{} [{}] {}", i + 1, s.status, s.title))
            .collect::<Vec<_>>()
            .join("\n")
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn blocked_outcomes_survive_checkpoints_and_reject_invented_evidence() {
        let mut plan = Plan::default();
        let old: Step = serde_json::from_str(r#"{"title":"Read","status":"pending"}"#).unwrap();
        plan.replace(vec![old]).unwrap();
        let step: Step = serde_json::from_value(serde_json::json!({
            "title":"Read","status":"blocked","blocker":"File missing","evidence_ids":["E1"]
        }))
        .unwrap();
        assert!(plan.replace_from_turn(vec![step.clone()], &[], 4).is_err());
        assert_eq!(plan.steps[0].status, "pending");
        let observation = crate::reasoning::observe(
            5,
            "read_file",
            &serde_json::json!({"ok":false,"evidence_id":"E1"}),
        );
        let mut observation = observation;
        observation.id = "E1".into();
        plan.replace_from_turn(vec![step], &[observation], 4)
            .unwrap();
        let restored: Plan = serde_json::from_value(serde_json::to_value(plan).unwrap()).unwrap();
        assert_eq!(restored.steps[0].blocker, "File missing");
    }
    #[test]
    fn rejects_ambiguous_progress_and_keeps_old_plan() {
        let mut p = Plan::default();
        p.replace(vec![Step {
            title: "Inspect".into(),
            status: "pending".into(),
            evidence_ids: vec![],
            blocker: String::new(),
        }])
        .unwrap();
        assert!(p
            .replace(vec![
                Step {
                    title: "A".into(),
                    status: "in_progress".into(),
                    evidence_ids: vec![],
                    blocker: String::new(),
                },
                Step {
                    title: "B".into(),
                    status: "in_progress".into(),
                    evidence_ids: vec![],
                    blocker: String::new(),
                }
            ])
            .is_err());
        assert_eq!(p.steps[0].title, "Inspect");
    }
}
