use std::collections::HashMap;

use crate::parser::{
    Declaration,
    SimpleType,
    Type,
    XenoType,
};
use crate::semantic::{
    simple_to_owned_type,
    AnalyzerListener,
    OwnedType,
    ScopeInfo,
};
use crate::{
    XenoDiagSeverity,
    XenoDiagnostic,
};

/// Rejects source intersections whose member domains are provably disjoint.
/// The hierarchy also normalizes these expressions to `NEVER`, so downstream
/// semantic queries retain correct bottom-type behavior after the diagnostic.
pub struct IntersectionValidator<'context> {
    scope: &'context ScopeInfo,
    source: &'context str,
    generic_params: HashMap<String, Option<String>>,
}

impl<'context> IntersectionValidator<'context> {
    pub fn new(scope: &'context ScopeInfo, source: &'context str) -> Self {
        Self {
            scope,
            source,
            generic_params: HashMap::new(),
        }
    }

    fn resolve_generic(&self, candidate: OwnedType) -> OwnedType {
        match candidate {
            OwnedType::Named { name, arguments } if arguments.is_empty() => {
                match self.generic_params.get(&name) {
                    Some(constraint) => OwnedType::Generic {
                        name,
                        constraint: constraint.clone(),
                        constraint_scope: Some(self.scope.module_path.clone()),
                    },
                    None => OwnedType::named(name),
                }
            }
            OwnedType::Named { name, arguments } => OwnedType::Named {
                name,
                arguments: arguments
                    .into_iter()
                    .map(|argument| self.resolve_generic(argument))
                    .collect(),
            },
            OwnedType::Array(inner) => OwnedType::Array(Box::new(self.resolve_generic(*inner))),
            OwnedType::Optional(inner) => {
                OwnedType::Optional(Box::new(self.resolve_generic(*inner)))
            }
            _ => candidate,
        }
    }

    /// The dotted path and member types of the first required struct field
    /// whose intersected member types are provably disjoint.
    fn never_field(&self, candidate: &OwnedType, depth: usize) -> Option<(String, Vec<OwnedType>)> {
        if depth > 16 {
            return None;
        }
        let hierarchy = &self.scope.type_hierarchy;
        let shape = hierarchy.struct_shape(candidate).ok()??;
        for field in shape.fields {
            // Optional-wrapped merges still admit `null`, so only bare intersections can be empty.
            let OwnedType::Intersection(members) = &field.ty else {
                continue;
            };
            let members = flatten_intersection(members);
            if hierarchy.intersection_is_never(&members) {
                return Some((field.name, members));
            }
            if let Some((path, members)) = self.never_field(&field.ty, depth + 1) {
                return Some((format!("{}.{path}", field.name), members));
            }
        }
        None
    }

    fn never_field_diagnostic(
        &self,
        items: &[SimpleType],
        resolved: &[OwnedType],
    ) -> Option<XenoDiagnostic> {
        let (right, (path, members)) = (1..resolved.len()).find_map(|right| {
            let prefix = OwnedType::Intersection(resolved[..=right].to_vec());
            self.never_field(&prefix, 0).map(|field| (right, field))
        })?;
        let types = match self
            .scope
            .type_hierarchy
            .first_disjoint_intersection_pair(&members)
        {
            Some((left, right)) => format!(
                "'{}' and '{}'",
                members[left].display_name(),
                members[right].display_name()
            ),
            None => format!(
                "'{}'",
                members
                    .iter()
                    .map(OwnedType::display_name)
                    .collect::<Vec<_>>()
                    .join("', '")
            ),
        };
        Some(XenoDiagnostic {
            tags: vec![],
            location: items[right].get_last_token(),
            message: format!(
                "Field '{path}' cannot be intersected because its types {types} have no common value."
            ),
            severity: XenoDiagSeverity::Err,
        })
    }
}

fn flatten_intersection(items: &[OwnedType]) -> Vec<OwnedType> {
    items
        .iter()
        .flat_map(|item| match item {
            OwnedType::Intersection(inner) => flatten_intersection(inner),
            item => vec![item.clone()],
        })
        .collect()
}

impl<'src, 'context> AnalyzerListener<'src> for IntersectionValidator<'context> {
    fn on_before_decl(&mut self, declaration: &Declaration, _errors: &mut Vec<XenoDiagnostic>) {
        self.generic_params.clear();
        if let Declaration::Type { generics, .. } = declaration {
            self.generic_params
                .extend(generics.as_deref().unwrap_or_default().iter().map(
                    |(name, constraint)| {
                        (
                            name.text(self.source).to_string(),
                            constraint.map(|constraint| constraint.text(self.source).to_string()),
                        )
                    },
                ));
        }
    }

    fn on_before_type(&mut self, (ty, _): &XenoType, errors: &mut Vec<XenoDiagnostic>) {
        let Type::Intersection(items) = ty else {
            return;
        };
        let resolved = items
            .iter()
            .map(|item| simple_to_owned_type(item, self.source))
            .map(|item| self.resolve_generic(item))
            .collect::<Vec<_>>();
        if !self.scope.type_hierarchy.intersection_is_never(&resolved) {
            errors.extend(self.never_field_diagnostic(items, &resolved));
            return;
        }

        let never = crate::semantic::type_names::NEVER;
        let (location, message) = self
            .scope
            .type_hierarchy
            .first_disjoint_intersection_pair(&resolved)
            .map_or_else(
                || {
                    (
                        items
                            .last()
                            .map(|item| item.get_last_token())
                            .unwrap_or_default(),
                        format!(
                            "Types '{}' cannot be intersected because their intersection is {never}.",
                            resolved
                                .iter()
                                .map(OwnedType::display_name)
                                .collect::<Vec<_>>()
                                .join("', '")
                        ),
                    )
                },
                |(left, right)| {
                    (
                        items[right].get_last_token(),
                        format!(
                            "Types '{}' and '{}' cannot be intersected because their intersection is {never}.",
                            resolved[left].display_name(),
                            resolved[right].display_name(),
                        ),
                    )
                },
            );
        errors.push(XenoDiagnostic {
            tags: vec![],
            location,
            message,
            severity: XenoDiagSeverity::Err,
        });
    }

    fn on_after_decl(&mut self, _declaration: &Declaration, _errors: &mut Vec<XenoDiagnostic>) {
        self.generic_params.clear();
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::path::PathBuf;

    use super::*;
    use crate::parser::SimpleType;
    use crate::semantic::{
        TypeHierarchy,
        BUILTIN_TYPES,
    };
    use crate::TokenData;

    fn scope() -> ScopeInfo {
        let mut type_hierarchy = TypeHierarchy::default();
        type_hierarchy.set_current_module("test");
        type_hierarchy.register_module("test", Vec::new());
        for semantic_type in BUILTIN_TYPES {
            type_hierarchy.insert_semantic_type(semantic_type);
        }
        ScopeInfo {
            module_path: "test".to_string(),
            abs_path: PathBuf::new(),
            own_types: Vec::new(),
            imported_types: HashMap::new(),
            import_selections: HashMap::new(),
            builtin_types: BUILTIN_TYPES
                .iter()
                .map(|semantic_type| semantic_type.name.to_string())
                .collect(),
            known_annotations: HashSet::new(),
            type_hierarchy,
            annotations: HashMap::new(),
        }
    }

    const FIXTURE_SOURCE: &str = "u8 string number";
    fn token(value: &str) -> TokenData {
        let start = FIXTURE_SOURCE.find(value).unwrap();
        TokenData::new(start, start + value.len())
    }

    #[test]
    fn rejects_provably_disjoint_builtin_types() {
        let left = token("u8");
        let right = token("string");
        let ty = (
            Type::Intersection(vec![
                SimpleType::Identifier(left, None),
                SimpleType::Identifier(right, None),
            ]),
            Vec::new(),
        );
        let mut diagnostics = Vec::new();

        IntersectionValidator::new(&scope(), FIXTURE_SOURCE).on_before_type(&ty, &mut diagnostics);

        assert_eq!(diagnostics.len(), 1);
        assert_eq!(
            diagnostics[0].message,
            "Types 'u8' and 'string' cannot be intersected because their intersection is NEVER."
        );
        assert_eq!(diagnostics[0].location.text(FIXTURE_SOURCE), "string");
    }

    #[test]
    fn allows_builtin_types_with_an_overlapping_domain() {
        let left = token("u8");
        let right = token("number");
        let ty = (
            Type::Intersection(vec![
                SimpleType::Identifier(left, None),
                SimpleType::Identifier(right, None),
            ]),
            Vec::new(),
        );
        let mut diagnostics = Vec::new();

        IntersectionValidator::new(&scope(), FIXTURE_SOURCE).on_before_type(&ty, &mut diagnostics);

        assert!(diagnostics.is_empty());
    }

    #[test]
    fn optional_disjoint_bases_overlap_at_the_absent_value() {
        let left = token("u8");
        let right = token("string");
        let ty = (
            Type::Intersection(vec![
                SimpleType::Optional(Box::new(SimpleType::Identifier(left, None))),
                SimpleType::Optional(Box::new(SimpleType::Identifier(right, None))),
            ]),
            Vec::new(),
        );
        let mut diagnostics = Vec::new();

        IntersectionValidator::new(&scope(), FIXTURE_SOURCE).on_before_type(&ty, &mut diagnostics);

        assert!(diagnostics.is_empty());
    }

    #[test]
    fn optional_and_required_disjoint_types_have_no_common_value() {
        let left = token("u8");
        let right = token("string");
        let ty = (
            Type::Intersection(vec![
                SimpleType::Optional(Box::new(SimpleType::Identifier(left, None))),
                SimpleType::Identifier(right, None),
            ]),
            Vec::new(),
        );
        let mut diagnostics = Vec::new();

        IntersectionValidator::new(&scope(), FIXTURE_SOURCE).on_before_type(&ty, &mut diagnostics);

        assert_eq!(diagnostics.len(), 1);
    }

    /// Diagnostics for the last declaration of `source`, with every
    /// declaration registered in the scope's hierarchy.
    fn struct_diagnostics(source: &str) -> Vec<XenoDiagnostic> {
        let tokens = crate::lexer::Lexer::tokenize(source).unwrap();
        let (ast, parse_errors) = crate::parser::Parser::parse(&tokens, source);
        assert!(parse_errors.is_empty(), "{parse_errors:#?}");
        let mut scope = scope();
        for declaration in &ast {
            if let Declaration::Type {
                name, generics, ty, ..
            } = declaration
            {
                scope.type_hierarchy.insert_declaration(
                    "test",
                    name.text(source),
                    crate::semantic::TypeDeclarationInfo::from_ast(
                        generics.as_deref(),
                        &ty.0,
                        source,
                    ),
                );
            }
        }
        let Some(Declaration::Type { ty, .. }) = ast.last() else {
            panic!("expected a type declaration");
        };
        let mut diagnostics = Vec::new();
        IntersectionValidator::new(&scope, source).on_before_type(ty, &mut diagnostics);
        diagnostics
    }

    #[test]
    fn rejects_struct_fields_with_disjoint_types() {
        let source = "type A = { a: string }; type B = { a: u8 }; type C = &A\n    &B;";
        let diagnostics = struct_diagnostics(source);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:#?}");
        assert_eq!(
            diagnostics[0].message,
            "Field 'a' cannot be intersected because its types 'string' and 'u8' have no common value."
        );
        assert_eq!(diagnostics[0].location.text(source), "B");
    }

    #[test]
    fn rejects_nested_struct_fields_with_disjoint_types() {
        let diagnostics = struct_diagnostics(concat!(
            "type X = { v: string }; type Y = { v: bool }; ",
            "type A = { inner: X }; type B = { inner: Y }; type C = &A&B;",
        ));
        assert_eq!(diagnostics.len(), 1, "{diagnostics:#?}");
        assert!(
            diagnostics[0].message.starts_with("Field 'inner.v' "),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn allows_struct_fields_with_overlapping_or_nullable_types() {
        for source in [
            "type A = { a: string }; type B = { a: string }; type C = &A&B;",
            "type A = { a: string }; type B = { a: \"x\" }; type C = &A&B;",
            "type A = { a: ?string }; type B = { a: ?u8 }; type C = &A&B;",
            "type A = { a: string }; type B = { b: u8 }; type C = &A&B;",
        ] {
            let diagnostics = struct_diagnostics(source);
            assert!(diagnostics.is_empty(), "{source}: {diagnostics:#?}");
        }
    }
}
