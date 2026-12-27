//! Per-resource constraint state. No formatted path/expression memo keys.
use super::compiled::{CompiledConstraint, ConstraintSeverity};
use octofhir_fhir_model::{
    ConstraintId, ExecutableExpression, FhirPathEvaluator, JsonVariables, NodeId, PreparedResource,
};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;

pub(super) type PlanCache = moka::future::Cache<String, Arc<ExecutableExpression>>;
type Key = (NodeId, ConstraintId, u32);

enum Slot {
    Ready(Option<Result<bool, String>>),
    Pending(usize),
}

pub(super) struct ConstraintRun {
    // Each constraint batch finishes before the next element is visited.
    // Reuse the plan list across siblings without reusing their results.
    pending: Vec<Arc<ExecutableExpression>>,
    entries: Vec<Slot>,
    source: Arc<Value>,
    resource: Option<PreparedResource>,
    native: bool,
    preparation_error: Option<String>,
    results: Option<HashMap<Key, bool>>,
    types: HashMap<String, u32>,
    plans: HashMap<String, Result<Arc<ExecutableExpression>, String>>,
}

impl ConstraintRun {
    pub(super) fn new(source: Arc<Value>, reuse_results: bool) -> Self {
        Self {
            pending: Vec::new(),
            entries: Vec::new(),
            source,
            resource: None,
            native: false,
            preparation_error: None,
            results: reuse_results.then(HashMap::new),
            types: HashMap::new(),
            plans: HashMap::new(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn evaluate<'run>(
        &'run mut self,
        evaluator: &dyn FhirPathEvaluator,
        cache: &PlanCache,
        data: &Value,
        typ: Option<&str>,
        variables: &JsonVariables,
        constraints: &[CompiledConstraint],
        arc_hint: Option<Arc<Value>>,
    ) -> impl ExactSizeIterator<Item = Option<Result<bool, String>>> + use<'run> {
        let entries = &mut self.entries;
        entries.clear();
        entries.reserve_exact(constraints.len());
        // Structural checks, bindings and warning-only batches need no FHIRPath tree.
        if constraints
            .iter()
            .all(|c| c.severity == ConstraintSeverity::Warning)
        {
            entries.resize_with(constraints.len(), || Slot::Ready(None));
            return resolve(entries, Ok(Vec::new()));
        }
        let resource = match &self.resource {
            Some(resource) => resource,
            None => {
                let prepared = match evaluator
                    .prepare_resource(self.source.clone(), variables)
                    .await
                {
                    Ok(Some(resource)) => {
                        self.native = true;
                        resource
                    }
                    fallback => {
                        self.preparation_error = fallback.err().map(|error| error.to_string());
                        PreparedResource::new(self.source.clone(), Arc::new(()))
                    }
                };
                self.resource.insert(prepared)
            }
        };
        let Some(node) = resource.node_id(data) else {
            entries.extend(constraints.iter().map(|c| {
                Slot::Ready(
                    (c.severity != ConstraintSeverity::Warning)
                        .then(|| Err("Constraint node is not in the prepared resource".into())),
                )
            }));
            return resolve(entries, Ok(Vec::new()));
        };
        let type_id = match typ.filter(|_| self.results.is_some()) {
            None => 0,
            Some(name) => {
                let next = self.types.len() as u32 + 1;
                if let Some(id) = self.types.get(name) {
                    *id
                } else {
                    self.types.insert(name.to_string(), next);
                    next
                }
            }
        };
        // Small single-root batches can reuse earlier slots directly, even
        // when a concurrent cache eviction removes the compiled expression.
        let local_plans = arc_hint.is_none() || self.results.is_some() || constraints.len() > 16;
        let pending = &mut self.pending;
        pending.clear();
        let mut batch_positions = HashMap::new();
        for constraint in constraints {
            if constraint.severity == ConstraintSeverity::Warning {
                entries.push(Slot::Ready(None));
                continue;
            }
            if let Some(error) = &self.preparation_error {
                entries.push(Slot::Ready(Some(Err(error.clone()))));
                continue;
            }
            let expression = constraint.expression.as_str();
            if !local_plans
                && let Some(index) = constraints[..entries.len()].iter().position(|c| {
                    c.severity != ConstraintSeverity::Warning && c.expression == expression
                })
                && let Slot::Pending(position) = entries[index]
            {
                entries.push(Slot::Pending(position));
                continue;
            }
            let plan = if let Some(plan) = self.plans.get(expression) {
                plan.clone()
            } else {
                let plan = match cache.get(expression).await {
                    Some(plan) => Ok(plan),
                    None => cache
                        .try_get_with_by_ref(expression, async {
                            evaluator.compile_handle(expression).await.map(Arc::new)
                        })
                        .await
                        .map_err(|error| error.to_string()),
                };
                // The single root batch runs once. Retain failures and plans
                // that may recur on repeated elements or overlapping profiles.
                if local_plans || plan.is_err() {
                    self.plans.insert(expression.to_owned(), plan.clone());
                }
                plan
            };
            let plan = match plan {
                Err(error) => {
                    entries.push(Slot::Ready(Some(Err(error))));
                    continue;
                }
                Ok(plan) => plan,
            };
            let id = plan.id();
            if let Some(known) = self
                .results
                .as_ref()
                .and_then(|results| results.get(&(node, id, type_id)))
            {
                entries.push(Slot::Ready(Some(Ok(*known))));
                continue;
            }
            // Most batches have only a few plans. Reuse the positions in that
            // short batch, with indexed lookup for unusually large groups.
            let next = pending.len();
            let position = if constraints.len() <= 8 {
                pending
                    .iter()
                    .position(|plan| plan.id() == id)
                    .unwrap_or(next)
            } else {
                *batch_positions.entry(id).or_insert(next)
            };
            entries.push(Slot::Pending(position));
            if position == next {
                pending.push(plan);
            }
        }
        let evaluated = if pending.is_empty() {
            Ok(Vec::new())
        } else if self.native {
            evaluator
                .evaluate_prepared_constraints(resource, node, data, typ, variables, pending)
                .await
        } else {
            let expressions: Vec<_> = pending.iter().map(|plan| plan.expression()).collect();
            evaluator
                .evaluate_constraints_shared_context_typed(
                    arc_hint.unwrap_or_else(|| Arc::new(data.clone())),
                    typ,
                    variables,
                    &expressions,
                )
                .await
        };
        let evaluated = match evaluated {
            Ok(values) if values.len() == pending.len() => Ok(values),
            Ok(_) => Err("Evaluator returned an incorrect constraint result count".to_owned()),
            Err(error) => Err(error.to_string()),
        };
        if let (Some(results), Ok(values)) = (&mut self.results, &evaluated) {
            for (plan, value) in pending.iter().zip(values) {
                if let Ok(satisfied) = value {
                    results.insert((node, plan.id(), type_id), *satisfied);
                }
            }
        }
        resolve(entries, evaluated)
    }
}

// Drain in constraint order so the next sibling can reuse the slot storage.
// A caller dropping the iterator early must not leak results into the next batch.
fn resolve(
    entries: &mut Vec<Slot>,
    evaluated: Result<Vec<octofhir_fhir_model::Result<bool>>, String>,
) -> impl ExactSizeIterator<Item = Option<Result<bool, String>>> + '_ {
    entries.drain(..).map(move |entry| match entry {
        Slot::Ready(value) => value,
        Slot::Pending(position) => Some(match &evaluated {
            Ok(values) => values[position]
                .as_ref()
                .copied()
                .map_err(ToString::to_string),
            Err(error) => Err(error.clone()),
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use octofhir_fhir_model::{
        CompiledExpression, EmptyModelProvider, EvaluationResult, FhirPathConstraint, ModelError,
        ModelProvider, Result as ModelResult, ValidationResult,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct BatchOnlyEvaluator {
        prepared: AtomicUsize,
        compiled: AtomicUsize,
        evaluated: AtomicUsize,
        expression_count: AtomicUsize,
        short_batch: bool,
        fail_prepare: bool,
        expected_source: Option<Arc<Value>>,
    }

    #[async_trait]
    impl FhirPathEvaluator for BatchOnlyEvaluator {
        async fn prepare_resource(
            &self,
            source: Arc<Value>,
            variables: &JsonVariables,
        ) -> ModelResult<Option<PreparedResource>> {
            self.prepared.fetch_add(1, Ordering::Relaxed);
            if self.fail_prepare {
                return Err(ModelError::evaluation_error("Preparation failed"));
            }
            if let Some(expected) = &self.expected_source {
                assert!(Arc::ptr_eq(expected, &source));
                assert!(Arc::ptr_eq(expected, &variables["rootResource"]));
            }
            Ok(None)
        }

        async fn evaluate(&self, _: &str, _: Arc<Value>) -> ModelResult<EvaluationResult> {
            unreachable!("Validation must use the existing batch interface")
        }
        async fn evaluate_with_variables(
            &self,
            _: &str,
            _: Arc<Value>,
            _: &JsonVariables,
        ) -> ModelResult<EvaluationResult> {
            unreachable!("Validation must use the existing batch interface")
        }
        async fn compile(&self, expression: &str) -> ModelResult<CompiledExpression> {
            self.compiled.fetch_add(1, Ordering::Relaxed);
            tokio::task::yield_now().await;
            Ok(if expression == "invalid" {
                CompiledExpression::invalid(expression.into(), "Invalid syntax".into())
            } else {
                CompiledExpression::new(expression.into(), expression.into(), true)
            })
        }
        async fn validate_expression(&self, _: &str) -> ModelResult<ValidationResult> {
            unreachable!("The default handle API uses compile")
        }
        fn model_provider(&self) -> &dyn ModelProvider {
            &EmptyModelProvider
        }
        async fn validate_constraints(
            &self,
            _: Arc<Value>,
            _: &[FhirPathConstraint],
        ) -> ModelResult<ValidationResult> {
            unreachable!("Validation must use the existing batch interface")
        }
        async fn evaluate_constraints_shared_context_typed(
            &self,
            _: Arc<Value>,
            typ: Option<&str>,
            _: &JsonVariables,
            expressions: &[&str],
        ) -> ModelResult<Vec<ModelResult<bool>>> {
            self.evaluated.fetch_add(1, Ordering::Relaxed);
            self.expression_count
                .fetch_add(expressions.len(), Ordering::Relaxed);
            Ok(if self.short_batch {
                Vec::new()
            } else {
                expressions
                    .iter()
                    .map(|expression| match *expression {
                        "error" => Err(ModelError::evaluation_error("Evaluation failed")),
                        "false" => Ok(false),
                        _ => Ok(typ != Some("date")),
                    })
                    .collect()
            })
        }
    }

    fn constraint(expression: &str) -> CompiledConstraint {
        CompiledConstraint {
            key: expression.into(),
            expression: expression.into(),
            human: expression.into(),
            severity: ConstraintSeverity::Error,
        }
    }

    #[tokio::test]
    async fn preparation_failures_are_local_to_one_resource() {
        let mut evaluator = BatchOnlyEvaluator {
            fail_prepare: true,
            ..Default::default()
        };
        let cache = PlanCache::new(16);
        let vars = JsonVariables::new();
        let source = Arc::new(serde_json::json!({"resourceType":"Patient"}));
        let mut run = ConstraintRun::new(source.clone(), false);
        for _ in 0..2 {
            let errors = run
                .evaluate(
                    &evaluator,
                    &cache,
                    &source,
                    None,
                    &vars,
                    &[constraint("ok")],
                    None,
                )
                .await
                .collect::<Vec<_>>();
            assert!(matches!(&errors[0], Some(Err(msg)) if msg.contains("Preparation failed")));
        }
        assert_eq!(evaluator.prepared.load(Ordering::Relaxed), 1);
        assert_eq!(evaluator.evaluated.load(Ordering::Relaxed), 0);
        evaluator.fail_prepare = false;
        let mut next = ConstraintRun::new(source.clone(), false);
        assert_eq!(
            next.evaluate(
                &evaluator,
                &cache,
                &source,
                None,
                &vars,
                &[constraint("ok")],
                None
            )
            .await
            .collect::<Vec<_>>(),
            vec![Some(Ok(true))]
        );
        assert_eq!(evaluator.prepared.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn dropping_a_partial_batch_releases_slots_for_reuse() {
        let evaluator = BatchOnlyEvaluator::default();
        let source = Arc::new(serde_json::json!(["Alice", "Beth"]));
        let mut run = ConstraintRun::new(source.clone(), false);
        let cache = PlanCache::new(16);
        let vars = JsonVariables::new();
        let mut results = run
            .evaluate(
                &evaluator,
                &cache,
                &source[0],
                Some("string"),
                &vars,
                &[
                    constraint("false"),
                    constraint("invalid"),
                    constraint("error"),
                ],
                None,
            )
            .await;
        assert_eq!(results.next(), Some(Some(Ok(false))));
        drop(results);
        assert!(run.entries.is_empty());
        let storage = run.entries.as_ptr();
        let next = run
            .evaluate(
                &evaluator,
                &cache,
                &source[1],
                Some("string"),
                &vars,
                &[constraint("ok")],
                None,
            )
            .await
            .collect::<Vec<_>>();
        assert_eq!(next, [Some(Ok(true))]);
        assert_eq!(run.entries.as_ptr(), storage);
    }

    #[tokio::test]
    async fn consecutive_elements_keep_only_their_own_constraint_results() {
        let evaluator = BatchOnlyEvaluator::default();
        let source = Arc::new(serde_json::json!({"given":["Alice", "Beth", "Claire"]}));
        let mut run = ConstraintRun::new(source.clone(), false);
        let cache = PlanCache::new(16);
        let vars = JsonVariables::new();
        let mut warning = constraint("ok");
        warning.severity = ConstraintSeverity::Warning;
        let first = run
            .evaluate(
                &evaluator,
                &cache,
                &source["given"][0],
                Some("string"),
                &vars,
                &[
                    constraint("false"),
                    constraint("error"),
                    constraint("false"),
                ],
                None,
            )
            .await
            .collect::<Vec<_>>();
        assert!(matches!(
            first.as_slice(),
            [Some(Ok(false)), Some(Err(_)), Some(Ok(false))]
        ));
        let second = run
            .evaluate(
                &evaluator,
                &cache,
                &source["given"][1],
                Some("string"),
                &vars,
                &[warning],
                None,
            )
            .await
            .collect::<Vec<_>>();
        assert_eq!(second, [None]);
        let last = run
            .evaluate(
                &evaluator,
                &cache,
                &source["given"][2],
                Some("string"),
                &vars,
                &[constraint("ok")],
                None,
            )
            .await
            .collect::<Vec<_>>();
        assert_eq!(last, [Some(Ok(true))]);
        assert_eq!(evaluator.evaluated.load(Ordering::Relaxed), 2);
        // Two distinct plans on Alice, none on Beth, only the new plan on Claire.
        assert_eq!(evaluator.expression_count.load(Ordering::Relaxed), 3);
    }

    #[tokio::test]
    async fn prepare_only_at_first_enforced_constraint() {
        let evaluator = BatchOnlyEvaluator::default();
        let source = Arc::new(serde_json::json!({"resourceType":"Patient"}));
        let mut run = ConstraintRun::new(source.clone(), false);
        let vars = JsonVariables::new();
        let cache = PlanCache::new(16);
        let mut warning = constraint("warning");
        warning.severity = ConstraintSeverity::Warning;
        assert_eq!(
            run.evaluate(&evaluator, &cache, &source, None, &vars, &[warning], None)
                .await
                .collect::<Vec<_>>(),
            vec![None]
        );
        assert_eq!(evaluator.prepared.load(Ordering::Relaxed), 0);
        for _ in 0..2 {
            assert_eq!(
                run.evaluate(
                    &evaluator,
                    &cache,
                    &source,
                    None,
                    &vars,
                    &[constraint("ok")],
                    None
                )
                .await
                .collect::<Vec<_>>(),
                vec![Some(Ok(true))]
            );
        }
        assert_eq!(evaluator.prepared.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn public_provider_reuses_plans_without_rechecking_all_expressions_at_the_root() {
        use crate::{FhirSchema, FhirVersion, ValidationProviderBuilder};
        use octofhir_fhir_model::ValidationProvider;
        let schema:FhirSchema=serde_json::from_value(serde_json::json!({
            "url":"https://example.org/Local","name":"Local","type":"Patient","kind":"resource","class":"resource",
            "constraint":{"one":{"human":"Example","expression":"true","severity":"error"}}
        })).unwrap();
        let evaluator = Arc::new(BatchOnlyEvaluator::default());
        let provider = ValidationProviderBuilder::new(FhirVersion::R4)
            .with_schemas(std::collections::HashMap::from([(
                schema.name.clone(),
                schema,
            )]))
            .with_fhirpath(evaluator.clone())
            .build()
            .unwrap();
        let resource = serde_json::json!({"resourceType":"Patient"});
        for _ in 0..3 {
            assert!(
                provider
                    .validate(&resource, "https://example.org/Local")
                    .await
                    .unwrap()
            );
        }
        assert_eq!(evaluator.compiled.load(Ordering::Relaxed), 1);
        assert_eq!(evaluator.evaluated.load(Ordering::Relaxed), 3);
        let second = Arc::new(BatchOnlyEvaluator::default());
        let provider = provider.with_fhirpath_evaluator(second.clone());
        assert!(provider.validate(&resource, "Local").await.unwrap());
        assert_eq!(second.compiled.load(Ordering::Relaxed), 1);
        assert_eq!(second.evaluated.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn nested_rules_keep_first_match_and_all_repetitions_after_unchecked_fields() {
        let schema: crate::FhirSchema = serde_json::from_value(serde_json::json!({
            "url":"https://example.org/Tree", "name":"Tree", "type":"Tree",
            "kind":"resource", "class":"resource",
            "elements":{"item":{"type":"BackboneElement","array":true,"elements":{
                "label":{"type":"string"},
                "tag":{"type":"string","array":true,"constraint":{
                    "tag-rule":{"severity":"error","human":"Invalid tag","expression":"false"}
                }},
                "child":{"array":true,"elementReference":["https://example.org/Tree","elements","item"]}
            }}}
        })).unwrap();
        let evaluator = Arc::new(BatchOnlyEvaluator::default());
        let validator = super::super::FhirValidator::from_schemas(
            HashMap::from([(schema.name.clone(), schema)]),
            Some(evaluator.clone()),
        );
        let plan = validator
            .prepare_validation(vec!["Tree".into()])
            .await
            .unwrap();
        let resource = Arc::new(serde_json::json!({"resourceType":"Tree","item":[
            {"label":"no rules"},
            {"label":"parent","child":[{"label":"nested","tag":["a","b"]}]},
            {"label":"sibling","tag":["c"]}
        ]}));
        let result = plan.validate_shared(&resource).await;
        let paths: Vec<_> = result
            .errors
            .iter()
            .filter(|error| error.constraint_key.as_deref() == Some("tag-rule"))
            .map(|error| serde_json::json!(error.path))
            .collect();
        assert_eq!(
            paths,
            vec![
                serde_json::json!(["Tree", "item[1]", "child[0]", "tag[0]"]),
                serde_json::json!(["Tree", "item[1]", "child[0]", "tag[1]"]),
                serde_json::json!(["Tree", "item[2]", "tag[0]"]),
            ],
            "{:?}",
            result.errors
        );
        assert_eq!(evaluator.evaluated.load(Ordering::Relaxed), 3);
    }

    #[tokio::test]
    async fn shared_validation_prepares_the_original_json_allocation() {
        let source = Arc::new(serde_json::json!({"resourceType": "Patient"}));
        let evaluator = Arc::new(BatchOnlyEvaluator {
            expected_source: Some(source.clone()),
            ..Default::default()
        });
        let validator = super::super::FhirValidator::from_schemas(
            crate::get_schemas(crate::FhirVersion::R4).clone(),
            Some(evaluator),
        );
        assert!(
            validator
                .validate_shared(&source, vec!["Patient".into()])
                .await
                .valid
        );
    }

    #[tokio::test]
    async fn shared_context_batch_keeps_duplicate_slots_and_memoizes_by_declared_type() {
        let evaluator = BatchOnlyEvaluator::default();
        let cache = PlanCache::new(16);
        let source = Arc::new(serde_json::json!("2000-01-02"));
        let vars = JsonVariables::new();
        let mut run = ConstraintRun::new(source.clone(), true);
        let mut constraints: Vec<_> = [
            "ok", "ok", "false", "error", "error", "invalid", "invalid", "warning",
        ]
        .into_iter()
        .map(constraint)
        .collect();
        constraints.last_mut().unwrap().severity = ConstraintSeverity::Warning;
        for _ in 0..2 {
            let result = run
                .evaluate(
                    &evaluator,
                    &cache,
                    &source,
                    None,
                    &vars,
                    &constraints,
                    Some(source.clone()),
                )
                .await
                .collect::<Vec<_>>();
            assert_eq!(result.len(), 8);
            assert_eq!(result[0], Some(Ok(true)));
            assert_eq!(result[1], Some(Ok(true)));
            assert_eq!(result[2], Some(Ok(false)));
            for entry in &result[3..7] {
                assert!(matches!(entry, Some(Err(_))));
            }
            assert_eq!(result[3], result[4]);
            assert_eq!(result[5], result[6]);
            assert_eq!(result[7], None);
        }
        assert_eq!(evaluator.compiled.load(Ordering::Relaxed), 4);
        // Evaluation errors are retried, successful booleans are memoized.
        assert_eq!(evaluator.evaluated.load(Ordering::Relaxed), 2);
        let result = run
            .evaluate(
                &evaluator,
                &cache,
                &source,
                Some("date"),
                &vars,
                &[constraint("ok")],
                None,
            )
            .await
            .collect::<Vec<_>>();
        assert_eq!(result, vec![Some(Ok(false))]);
        assert_eq!(evaluator.evaluated.load(Ordering::Relaxed), 3);
    }

    #[tokio::test]
    async fn indexed_batch_reuses_results_by_plan_after_reordering() {
        let evaluator = BatchOnlyEvaluator::default();
        let cache = PlanCache::new(16);
        let source = Arc::new(serde_json::json!({}));
        let vars = JsonVariables::new();
        let mut run = ConstraintRun::new(source.clone(), true);
        let mut constraints: Vec<_> = (0..9).map(|i| constraint(&format!("ok{i}"))).collect();
        constraints.push(constraint("false"));
        constraints.push(constraint("ok0"));
        for _ in 0..2 {
            let result = run
                .evaluate(&evaluator, &cache, &source, None, &vars, &constraints, None)
                .await
                .collect::<Vec<_>>();
            for (slot, rule) in result.iter().zip(&constraints) {
                assert_eq!(slot, &Some(Ok(rule.expression != "false")));
            }
            assert_eq!(result.len(), constraints.len());
            constraints.rotate_left(3);
        }
        assert_eq!(evaluator.evaluated.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn malformed_shared_context_batch_is_reported_for_every_duplicate() {
        let evaluator = BatchOnlyEvaluator {
            short_batch: true,
            ..Default::default()
        };
        let source = Arc::new(serde_json::json!({}));
        let vars = JsonVariables::new();
        let mut run = ConstraintRun::new(source.clone(), true);
        let result = run
            .evaluate(
                &evaluator,
                &PlanCache::new(16),
                &source,
                None,
                &vars,
                &[constraint("ok"), constraint("ok")],
                None,
            )
            .await
            .collect::<Vec<_>>();
        assert_eq!(result.len(), 2);
        assert_eq!(result[0], result[1]);
        assert!(matches!(&result[0], Some(Err(error)) if error.contains("result count")));
    }

    #[tokio::test]
    async fn one_schema_resolves_duplicate_slots_without_a_resource_memo() {
        let evaluator = BatchOnlyEvaluator::default();
        let cache = PlanCache::new(0);
        let source = Arc::new(serde_json::json!({}));
        let vars = JsonVariables::new();
        let mut run = ConstraintRun::new(source.clone(), false);
        let result = run
            .evaluate(
                &evaluator,
                &cache,
                &source,
                None,
                &vars,
                &[constraint("ok"), constraint("false"), constraint("ok")],
                Some(source.clone()),
            )
            .await
            .collect::<Vec<_>>();
        assert_eq!(result, [Some(Ok(true)), Some(Ok(false)), Some(Ok(true))]);
        assert!(run.results.is_none());
        assert_eq!(evaluator.compiled.load(Ordering::Relaxed), 2);
        assert_eq!(evaluator.evaluated.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn concurrent_validations_share_one_handle_compilation() {
        let evaluator = Arc::new(BatchOnlyEvaluator::default());
        let cache = PlanCache::new(16);
        let mut tasks = Vec::new();
        for _ in 0..8 {
            let evaluator = evaluator.clone();
            let cache = cache.clone();
            tasks.push(tokio::spawn(async move {
                let source = Arc::new(serde_json::json!({}));
                let vars = JsonVariables::new();
                let mut run = ConstraintRun::new(source.clone(), true);
                let result = run
                    .evaluate(
                        evaluator.as_ref(),
                        &cache,
                        &source,
                        None,
                        &vars,
                        &[constraint("ok")],
                        None,
                    )
                    .await
                    .collect::<Vec<_>>();
                assert_eq!(result, vec![Some(Ok(true))]);
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
        assert_eq!(evaluator.compiled.load(Ordering::Relaxed), 1);
        assert_eq!(evaluator.evaluated.load(Ordering::Relaxed), 8);
    }
}
