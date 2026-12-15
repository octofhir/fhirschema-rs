# Upgrading from 0.3.43 to 0.4.0

Use the same release line in every crate that exchanges schema or validator types.

```toml
[dependencies]
octofhir-fhirschema = { version = "0.4", default-features = false }
```

Retain default features if you import the HTTP integrations. Run
`cargo tree -d` and `cargo tree -e features -i octofhir-fhirschema` after
updating your lockfile. If Cargo reports an ambiguous package, inspect
both version-qualified reverse trees and update their parents. Two versions
can embed separate catalogs and their Rust types are distinct.

## Fix compilation errors

| Public type | Migration for existing callers |
| --- | --- |
| StructureDefinitionType | Supply `aggregation: None` when the source has no aggregation restrictions. |
| StructureDefinitionExtension | Supply `value_uri: None` when no URI value is present. |
| FhirSchemaElement | Use `..Default::default()` for unspecified fields. Preserve `resource_types`, `bundled_only`, `content_reference_profile`, `pattern_exact`, `min_value`, `max_value` and `max_length` when copying an existing element. |
| CompiledSchema | Set `type_name` to the declared FHIR type. A profile name can differ from its resource type. |
| CompiledElement | Preserve `unresolved_content_profile`, `resource_types`, `invariant_type`, `pattern_exact` and `limits`. Use defaults for an unconstrained new field. |
| CompiledTypeInfo | Handle the new `Coding` and `Attachment` variants in exhaustive matches. |

Recompile derived schemas from the original StructureDefinitions to retain
new constraints. Prefer translation over fabricating compiled plans.
For release-specific input normalization use `StructureDefinition::from_json_for_version`.

## Choose validation policy

Reuse one provider per catalog. `FhirValidator::from_embedded(version, evaluator)`
selects the core release. Pass a FHIRPath evaluator for expression checks.
Enable `with_core_codings(version, check_displays)` explicitly if the server
should check core codes offline. Register local definitions with
`with_local_terminology`. Keep provider selection and network access under
application control.

The `ucum` feature supports unit conversion for coded Questionnaire bounds.
Use `markdown` for CommonMark parsing with the HTML policy. Leave publication
checks off for ordinary clinical resources. Test $validate, create and update
against the same profile and terminology configuration before rollout.

Enable `with_questionnaire_target_constraints(true)` only with a trusted
Questionnaire provider and an evaluator configured for the intended data
access policy. Contained forms do not supply executable targets. The check
supports FHIRPath, form-level variables via `defineVariable`, and matching
items by linkId. It reports unavailable evaluations as warnings. It does
not implement CQL or arbitrary location expressions.
