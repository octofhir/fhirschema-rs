//! Resolve profile links at compile time, using only the configured schema
//! provider. A cycle is a link into the compiled tree, never an unbounded
//! expansion. Local cardinality belongs to the referencing site.

use super::{CompileError, FhirSchema, FhirSchemaElement, MAX_EXPANSION_DEPTH, SchemaCompiler};
use async_recursion::async_recursion;
use std::collections::{HashMap, HashSet};

type Path = Vec<String>;
type Elements = HashMap<String, FhirSchemaElement>;

// A schema path omits the root type. The complete profile URI includes it.
// These namespaces must not alias, even when the child paths are identical.
#[derive(Eq, PartialEq, Hash)]
pub(super) enum Target {
    Profile(String),
    Path(Path),
}

fn profile_path(canonical: &str) -> Option<Path> {
    let (url, fragment) = canonical.split_once('#')?;
    if !url.contains(':') || fragment.contains('#') || canonical.chars().any(char::is_whitespace) {
        return None;
    }
    let mut parts = fragment.split('.');
    if parts.next()?.is_empty() {
        return None;
    }
    let mut path = vec![url.to_owned()];
    for key in parts {
        if key.is_empty() {
            return None;
        }
        path.extend(["elements".into(), key.to_owned()]);
    }
    (path.len() > 1).then_some(path)
}

fn lookup<'a>(schema: &'a FhirSchema, path: &[String]) -> Option<&'a FhirSchemaElement> {
    let (_, mut rest) = path.split_first()?;
    let mut elements = schema.elements.as_ref()?;
    while let [marker, name, tail @ ..] = rest {
        if marker != "elements" {
            return None;
        }
        let child = elements.get(name)?;
        if tail.is_empty() {
            return Some(child);
        }
        elements = child.elements.as_ref()?;
        rest = tail;
    }
    None
}

impl SchemaCompiler {
    /// Resolve one declaration without expanding recursive child profiles.
    pub(in crate::validation) async fn has_content_target(&self, canonical: &str) -> bool {
        let Some(path) = profile_path(canonical) else {
            return false;
        };
        let (url, version) = path[0]
            .split_once('|')
            .map_or((path[0].as_str(), None), |(url, v)| (url, Some(v)));
        let Some(schema) = self.schema_provider.get_schema_by_url(url).await else {
            return false;
        };
        if schema.url != url
            || version.is_some_and(|v| schema.version.as_deref() != Some(v))
            || canonical
                .split_once('#')
                .and_then(|(_, id)| id.split('.').next())
                != Some(schema.type_name.as_str())
        {
            return false;
        }
        self.resolve_chain(&schema)
            .await
            .is_ok_and(|chain| lookup(&self.merge_chain(&chain), &path).is_some())
    }

    /// Follow additional constraints on the target itself. This is separate
    /// from recursion through child elements. Each definition contributes at
    /// most once, even for two profiles that refer back to each other.
    async fn linked_shape(
        &self,
        reference: &[String],
        profile: Option<&str>,
    ) -> Result<Option<FhirSchemaElement>, CompileError> {
        let mut reference = reference.to_vec();
        let mut visited = HashSet::new();
        let mut layers = Vec::new();
        let mut next = profile.map(str::to_owned);
        while visited.insert(reference.clone()) {
            if layers.len() >= MAX_EXPANSION_DEPTH {
                return Ok(None);
            }
            let Some(url) = reference.first() else {
                return Ok(None);
            };
            let (base, version) = url
                .split_once('|')
                .map_or((url.as_str(), None), |(u, v)| (u, Some(v)));
            let Some(schema) = self.schema_provider.get_schema_by_url(base).await else {
                return Ok(None);
            };
            if version.is_some() && version != schema.version.as_deref() {
                return Ok(None);
            }
            let source = self.merge_chain(&self.resolve_chain(&schema).await?);
            if let Some(canonical) = next.as_deref()
                && let Some((_, fragment)) = canonical.split_once('#')
                && fragment.split('.').next() != Some(schema.type_name.as_str())
            {
                return Ok(None);
            }
            let Some(target) = lookup(&source, &reference) else {
                return Ok(None);
            };
            layers.push(target.clone());
            next = target.content_reference_profile.clone();
            let Some(canonical) = next.as_deref() else {
                break;
            };
            let Some(path) = profile_path(canonical) else {
                return Ok(None);
            };
            reference = path;
        }
        Ok(layers
            .into_iter()
            .rev()
            .reduce(|base, overlay| self.merge_elements(&base, &overlay)))
    }

    #[async_recursion]
    pub(super) async fn link_contents(
        &self,
        elements: &mut Elements,
        path: &mut Path,
        links: &mut HashMap<Target, Path>,
        depth: usize,
    ) -> Result<(), CompileError> {
        if depth >= MAX_EXPANSION_DEPTH {
            return Err(CompileError {
                message: "Excessively deep content reference".into(),
                schema_name: path.first().cloned(),
            });
        }
        for (name, item) in elements {
            if item.element_reference.is_none()
                && item.content_reference_profile.is_none()
                && item.elements.is_none()
            {
                continue;
            }
            let parent = path.len();
            path.extend(["elements".to_owned(), name.clone()]);
            let profile = item.content_reference_profile.as_deref();
            let reference = match profile {
                Some(canonical) => profile_path(canonical),
                None => item.element_reference.clone(),
            };
            if let Some(reference) = reference {
                let local = item.elements.is_some()
                    || item.constraint.is_some()
                    || item.required.is_some()
                    || item.excluded.is_some();
                // An already resolved unmodified target can be shared by
                // siblings and recursive children. Never share a local overlay.
                let id = match profile {
                    Some(canonical) => Target::Profile(canonical.to_owned()),
                    None => Target::Path(reference.clone()),
                };
                if !local && let Some(target) = links.get(&id) {
                    item.element_reference = Some(target.clone());
                    item.content_reference_profile = None;
                    path.truncate(parent);
                    continue;
                }
                // Plain references within this resource already point at
                // the right definition. No expansion is necessary.
                if (profile.is_some() || reference.first() != path.first() || local)
                    && let Some(target) = self.linked_shape(&reference, profile).await?
                {
                    if !local {
                        links.insert(id, path.clone());
                    }
                    let mut merged = self.merge_elements(&target, item);
                    merged.array = item.array;
                    merged.min = item.min;
                    merged.max = item.max;
                    merged.required_flag = item.required_flag;
                    merged.element_reference = None;
                    merged.content_reference_profile = None;
                    *item = merged;
                }
            }
            if let Some(children) = item.elements.as_mut() {
                self.link_contents(children, path, links, depth + 1).await?;
            }
            path.truncate(parent);
        }
        Ok(())
    }
}
