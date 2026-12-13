//! Compile registered profile alternatives with the same cycle guard as
//! ordinary inline types. No declaration in the instance can add a profile.
use super::super::{CompiledResourceProfile, CompiledResourceType, CompiledResourceTypes};
use super::{Arc, HashSet, SchemaCompiler};
use crate::types::StructureDefinitionType;

impl SchemaCompiler {
    pub(super) async fn compile_resource_types(
        &self,
        types: &[StructureDefinitionType],
        visiting: &HashSet<String>,
        depth: usize,
    ) -> CompiledResourceTypes {
        let mut alternatives = Vec::with_capacity(types.len());
        for allowed in types {
            let profiles = if let Some(profiles) =
                allowed.profile.as_ref().filter(|p| !p.is_empty())
            {
                let mut compiled = Vec::with_capacity(profiles.len());
                for canonical in profiles {
                    let (url, version) = canonical
                        .split_once('|')
                        .map_or((canonical.as_str(), None), |(url, v)| (url, Some(v)));
                    let Some(schema) = self.schema_provider.get_schema_by_url(url).await else {
                        continue;
                    };
                    if schema.kind != "resource"
                        || schema.url != url
                        || (allowed.code != "Resource" && schema.type_name != allowed.code)
                        || (version.is_some() && version != schema.version.as_deref())
                    {
                        continue;
                    }
                    if let Ok(profile) = self
                        .compile_loaded(&schema, visiting, depth + 1, None)
                        .await
                    {
                        let mut bundled_only = HashSet::new();
                        let mut targets = std::collections::HashMap::new();
                        // Only follow references declared on this profile and
                        // only one hop. A root cache lookup could deadlock on
                        // mutually referring profiles compiled concurrently.
                        for (key, element) in schema.elements.iter().flatten() {
                            if element.bundled_only == Some(true) {
                                bundled_only.insert(key.clone());
                            }
                            let Some(refs) = &element.refers else {
                                continue;
                            };
                            let mut choices = Vec::new();
                            for target in refs {
                                let (url, version) = target
                                    .split_once('|')
                                    .map_or((target.as_str(), None), |(u, v)| (u, Some(v)));
                                if let Some(s) = self.schema_provider.get_schema_by_url(url).await
                                    && s.kind == "resource"
                                    && s.url == url
                                    && (version.is_none() || version == s.version.as_deref())
                                    && let Ok(next) = Self::enter_schema(&schema, visiting)
                                    && let Ok(body) =
                                        self.compile_loaded(&s, &next, depth + 2, None).await
                                {
                                    choices.push((s.type_name.clone(), Arc::new(body)));
                                }
                            }
                            // An explicitly constrained local target needs one
                            // usable alternative. Missing profiles cannot grant
                            // permission to accept an arbitrary resource.
                            if !refs.is_empty() {
                                targets.insert(key.clone(), choices);
                            }
                        }
                        compiled.push(CompiledResourceProfile {
                            kind: schema.type_name.clone(),
                            schema: Arc::new(profile),
                            targets,
                            bundled_only,
                        });
                    }
                }
                Some(compiled)
            } else {
                None
            };
            alternatives.push(CompiledResourceType {
                code: allowed.code.clone(),
                profiles,
            });
        }
        CompiledResourceTypes {
            discriminator: None,
            alternatives,
        }
    }
}
