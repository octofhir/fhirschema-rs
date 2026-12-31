//! Classify each item once for both cardinality and slice-specific content.
use super::bundle::EntryIndex;
use super::{
    CompiledElement, CompiledSlice, CompiledSlicing, FhirSchemaErrorCode as Code, FhirValidator,
    JsonValue, ValidationError, compiled::SliceClassification, compiled::SlicingRules,
};
use std::collections::HashMap;

impl FhirValidator {
    /// Supply an offline reference scope for profile slicing at resolve().
    /// Keys are exact FHIR reference strings. No network access, URL rewriting,
    /// or fallback to a potentially unrelated resource with the same id.
    pub fn with_slice_targets(
        mut self,
        targets: HashMap<String, std::sync::Arc<JsonValue>>,
    ) -> Self {
        self.slice_targets = targets;
        self
    }

    /// Deep partial match for pattern matching in slicing.
    ///
    /// Matches if all keys in pattern exist in item with matching values.
    /// For arrays, uses "contains" semantics - every pattern element must match at least one item.
    pub fn deep_partial_match(item: &JsonValue, pattern: &JsonValue) -> bool {
        match pattern {
            // Null pattern matches anything
            JsonValue::Null => true,

            // Object pattern: all keys must exist in item with matching values
            JsonValue::Object(pattern_map) => {
                if pattern_map.is_empty() {
                    return true;
                }

                // An object pattern for a repeating element (`coding` in a CodeableConcept
                // pattern): some element of the array matches it.
                if let Some(items) = item.as_array() {
                    return items
                        .iter()
                        .any(|element| Self::deep_partial_match(element, pattern));
                }

                let Some(item_map) = item.as_object() else {
                    return false;
                };

                for (key, pattern_value) in pattern_map {
                    if let Some(stem) = key.strip_suffix("[x]") {
                        if !item_map.iter().any(|(name, value)| {
                            name.strip_prefix(stem).is_some_and(|suffix| {
                                suffix.starts_with(|c: char| c.is_ascii_uppercase())
                            }) && Self::deep_partial_match(value, pattern_value)
                        }) {
                            return false;
                        }
                        continue;
                    }
                    match item_map.get(key) {
                        None => return false,
                        Some(item_value) => {
                            if !Self::deep_partial_match(item_value, pattern_value) {
                                return false;
                            }
                        }
                    }
                }
                true
            }

            // Array pattern: every pattern element must find a match
            JsonValue::Array(pattern_array) => {
                if pattern_array.is_empty() {
                    return true;
                }

                let Some(item_array) = item.as_array() else {
                    return false;
                };

                for pattern_element in pattern_array {
                    let found = item_array.iter().any(|item_element| {
                        Self::deep_partial_match(item_element, pattern_element)
                    });
                    if !found {
                        return false;
                    }
                }
                true
            }

            // Scalar values: strict equality
            JsonValue::String(_) | JsonValue::Number(_) | JsonValue::Bool(_) => item == pattern,
        }
    }

    /// Return the matching slice names. Slices differentiated only by a
    /// terminology binding remain candidates when no value pattern matches.
    pub fn classify_slice(
        &self,
        item: &JsonValue,
        slices: &HashMap<String, CompiledSlice>,
    ) -> SliceClassification {
        let mut matched = Vec::new();
        let uncertain = self.candidates(item, slices, &mut matched, &EntryIndex::new(&[]));
        let names = || matched.iter().map(|s| s.name.clone()).collect();
        match matched.as_slice() {
            [] => SliceClassification::Unmatched,
            _ if uncertain => SliceClassification::Indeterminate(names()),
            [only] => SliceClassification::Matched(only.name.clone()),
            _ => SliceClassification::Ambiguous(names()),
        }
    }

    fn candidates<'a>(
        &self,
        item: &JsonValue,
        slices: &'a HashMap<String, CompiledSlice>,
        matched: &mut Vec<&'a CompiledSlice>,
        index: &EntryIndex<'_>,
    ) -> bool {
        matched.clear();
        let mut specific = false;
        let mut unresolved = false;
        for slice in slices.values() {
            let pattern = slice
                .match_value
                .as_ref()
                .filter(|p| !p.as_object().is_some_and(|o| o.is_empty()));
            if pattern.is_some_and(|p| !Self::deep_partial_match(item, p)) {
                continue;
            }
            if let Some(content) = slice.content.as_deref() {
                if content.type_info == super::CompiledTypeInfo::Reference
                    && let Some(types) = content.resource_types.as_deref()
                    && types.discriminator == Some(super::DiscriminatorType::Profile)
                {
                    // Only the target's actual structure can establish membership.
                    // A missing target is not evidence for or against a slice.
                    if let Some(resource) = item["reference"]
                        .as_str()
                        .and_then(|key| self.slice_targets.get(key))
                    {
                        if !self.matches_resource_type(resource, types, true, None) {
                            continue;
                        }
                    } else {
                        unresolved = true;
                    }
                } else if !self.matches_resource_slice(item, content, index) {
                    continue;
                }
            }
            let binding_only =
                pattern.is_none() && slice.schema.as_ref().is_some_and(|s| s.binding.is_some());
            if binding_only && specific {
                continue;
            }
            if !binding_only && !specific {
                specific = true;
                matched.clear();
            }
            matched.push(slice);
        }
        if matched.iter().any(|s| s.name.contains('/')) {
            // A child can match only with its ancestors. Leave unrelated
            // siblings in the candidate list to report genuine ambiguity.
            let names: std::collections::HashSet<_> =
                matched.iter().map(|s| s.name.as_str()).collect();
            matched.retain(|s| ancestors(&s.name).all(|parent| names.contains(parent)));
            let parents: std::collections::HashSet<_> =
                matched.iter().flat_map(|s| ancestors(&s.name)).collect();
            matched.retain(|s| !parents.contains(s.name.as_str()));
        }
        if matched.len() > 1 {
            matched.sort_unstable_by_key(|s| &s.name);
        }
        unresolved || (!specific && matched.len() > 1)
    }

    /// The global extension validator checks the declared extension itself.
    /// A local slice can additionally require fields of its value[x] choice.
    fn check_extension_slice(
        &self,
        item: &JsonValue,
        rule: &CompiledElement,
        errors: &mut Vec<ValidationError>,
        path: &str,
    ) {
        let Some(obj) = item.as_object() else {
            return;
        };
        for (name, value) in obj {
            if !name
                .strip_prefix("value")
                .is_some_and(|suffix| suffix.starts_with(|c: char| c.is_ascii_uppercase()))
            {
                continue;
            }
            let Some(choice) = rule
                .children
                .get(name)
                .or_else(|| rule.children.get("value[x]"))
            else {
                continue;
            };
            let Some(fields) = value.as_object() else {
                continue;
            };
            for required in &choice.required {
                if !Self::required_element_present(fields, required, &choice.children) {
                    errors.push(self.structural_issue(
                        Code::CardinalityViolation,
                        &format!("{path}.{name}"),
                        format!("Required element '{required}' is missing"),
                    ));
                }
            }
        }
    }

    /// Validate cardinality and slicing rules without revalidating item fields.
    pub fn validate_slicing(
        &self,
        items: &[JsonValue],
        slicing: &CompiledSlicing,
        errors: &mut Vec<ValidationError>,
        path: &str,
    ) {
        self.check_slicing(items, slicing, errors, path, None)
    }

    pub(super) fn check_slicing(
        &self,
        items: &[JsonValue],
        slicing: &CompiledSlicing,
        errors: &mut Vec<ValidationError>,
        path: &str,
        root: Option<&HashMap<String, CompiledElement>>,
    ) {
        if slicing.slices.is_empty() {
            return;
        }
        // Borrow names from the compiled schema and reuse one scratch buffer
        // for the full array. Definite and possible counts share a table.
        let mut counts = HashMap::<&str, (usize, usize)>::new();
        let mut matched = Vec::new();
        let mut tail = None;
        let entries = EntryIndex::new(items);
        for (index, item) in items.iter().enumerate() {
            let uncertain = self.candidates(item, &slicing.slices, &mut matched, &entries);
            match matched.as_slice() {
                [] => match slicing.rules {
                    SlicingRules::Closed => errors.push(self.structural_issue(
                        Code::SlicingUnmatched,
                        &format!("{path}[{index}]"),
                        "Item does not match any defined slice (closed slicing)",
                    )),
                    SlicingRules::OpenAtEnd => {
                        tail.get_or_insert(index);
                    }
                    SlicingRules::Open => {}
                },
                many if uncertain => {
                    for candidate in many {
                        counts.entry(candidate.name.as_str()).or_default().1 += 1;
                    }
                }
                [slice] => {
                    if let Some(start) = tail.take() {
                        errors.push(self.structural_issue(
                            Code::SlicingUnmatched,
                            &format!("{path}[{start}]"),
                            "Unmatched item appears before matched items (openAtEnd)",
                        ));
                    }
                    for name in std::iter::once(slice.name.as_str()).chain(ancestors(&slice.name)) {
                        counts.entry(name).or_default().0 += 1;
                        let Some(content) =
                            slicing.slices.get(name).and_then(|s| s.content.as_deref())
                        else {
                            continue;
                        };
                        let Some(root) = root else {
                            continue;
                        };
                        if content.type_info == super::CompiledTypeInfo::Extension {
                            self.check_extension_slice(
                                item,
                                content,
                                errors,
                                &format!("{path}[{index}]"),
                            );
                            continue;
                        }
                        let mut found = Vec::new();
                        self.validate_element_value(
                            item,
                            content,
                            &mut found,
                            &mut format!("{path}[{index}]"),
                            root,
                        );
                        // Type selects the entry without checking its profile.
                        // After selection, use the enclosing Bundle to resolve
                        // local targets that ordinary field validation cannot see.
                        if found.is_empty()
                            && let Some(types) = content
                                .children
                                .get("resource")
                                .and_then(|field| field.resource_types.as_deref())
                            && types.discriminator == Some(super::DiscriminatorType::Type)
                            && types.alternatives.iter().any(|a| {
                                a.profiles
                                    .iter()
                                    .flatten()
                                    .any(|p| !p.targets.is_empty() || !p.bundled_only.is_empty())
                            })
                            && !self.matches_resource_type(
                                &item["resource"],
                                types,
                                true,
                                Some((&entries, item)),
                            )
                        {
                            found.push(self.structural_issue(
                                Code::InvalidValue,
                                &format!("{path}[{index}].resource"),
                                "Bundled reference is missing or does not match an available target profile",
                            ));
                        }
                        for error in found {
                            if !errors
                                .iter()
                                .any(|e| e.path == error.path && e.message == error.message)
                            {
                                errors.push(error);
                            }
                        }
                    }
                }
                many => {
                    let names = many
                        .iter()
                        .map(|s| s.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    errors.push(self.structural_issue(
                        Code::SlicingAmbiguous,
                        &format!("{path}[{index}]"),
                        format!("Item matches multiple slices: {names}"),
                    ));
                }
            }
        }
        for (name, slice) in &slicing.slices {
            let (count, possible) = counts.get(name.as_str()).copied().unwrap_or_default();
            if let Some(min) = slice.min
                && count + possible < min.max(0) as usize
            {
                errors.push(self.structural_issue(
                    Code::SliceCardinality,
                    path,
                    format!("Slice '{name}' requires minimum {min} items, found {count}"),
                ));
            }
            if let Some(max) = slice.max
                && count > max.max(0) as usize
            {
                errors.push(self.structural_issue(
                    Code::SliceCardinality,
                    path,
                    format!("Slice '{name}' allows maximum {max} items, found {count}"),
                ));
            }
        }
    }
}

/// FHIR names reslices as parent/child. The separating slash is ASCII.
fn ancestors(name: &str) -> impl Iterator<Item = &str> {
    name.match_indices('/').map(move |(end, _)| &name[..end])
}
