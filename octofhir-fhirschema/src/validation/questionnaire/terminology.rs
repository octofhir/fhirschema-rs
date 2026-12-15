//! Send only the membership tuple to the configured service. Keep each
//! diagnostic at its original answer even when the lookup was shared.
use super::{ValidationError, error};
use crate::terminology::{TerminologyError, TerminologyService};
use std::collections::HashMap;

pub(in crate::validation) struct AnswerCheck {
    pub(super) key: (String, String, Option<String>),
    pub(super) path: String,
}

pub(in crate::validation) async fn check_codes(
    service: &dyn TerminologyService,
    checks: Vec<AnswerCheck>,
    errors: &mut Vec<ValidationError>,
    warnings: &mut Vec<ValidationError>,
) {
    let mut results = HashMap::new();
    for AnswerCheck { key, path } in checks {
        let result = match results.entry(key) {
            std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let (url, code, system) = entry.key();
                let verdict = match service.validate_code(url, code, system.as_deref()).await {
                    Ok(r) => Ok(r.valid),
                    Err(
                        TerminologyError::CodeNotInValueSet { .. }
                        | TerminologyError::RequiredBindingViolation { .. },
                    ) => Ok(false),
                    Err(e) => Err(e.code()),
                };
                *entry.insert(verdict)
            }
        };
        match result {
            Ok(true) => {}
            Ok(false) => errors.push(error(
                &path,
                "Answer code is outside the Questionnaire answerValueSet".into(),
            )),
            Err(reason) => {
                let mut issue = error(
                    &path,
                    "Could not verify membership in the Questionnaire answerValueSet".into(),
                );
                issue.error_type = reason.to_string();
                issue.constraint_severity = Some("warning".into());
                warnings.push(issue);
            }
        }
    }
}
