use crate::parser::SimpleType;
use crate::semantic::type_names as ty;
use crate::{
    TokenData,
    XenoDiagSeverity,
    XenoDiagnostic,
};

use super::{
    simple_to_owned_type,
    AnalyzerListener,
    OwnedType,
    ScopeInfo,
    TypeHierarchy,
};

/// Creates a fatal diagnostic when a source type contains a static semantic
/// type that has no native mapping for the target language.
///
/// Transparent aliases and built-in type utilities are evaluated recursively.
/// Source declarations and generic parameters remain representable by name.
pub fn unsupported_target_type_diagnostic(
    target: &str,
    ty: &SimpleType,
    hierarchy: &TypeHierarchy,
    source: &str,
    has_native_mapping: impl FnMut(&str) -> bool,
) -> Option<XenoDiagnostic> {
    let identifier = simple_type_identifier(ty)?;
    let evaluated = hierarchy.resolve_for_target(&simple_to_owned_type(ty, source));
    let type_name = first_unmapped_target_type(&evaluated, hierarchy, has_native_mapping)?;

    Some(XenoDiagnostic {
        tags: vec![],
        location: *identifier,
        message: format!(
            "{target} cannot represent type '{type_name}' because it has no native mapping."
        ),
        severity: XenoDiagSeverity::Err,
    })
}

/// Reports a missing or invalid plugin file-type configuration at a value-type
/// reference, including aliases, utilities, and nested generic arguments.
pub fn required_file_type_diagnostic(
    target: &str,
    configuration_error: Option<&str>,
    ty: &SimpleType,
    hierarchy: &TypeHierarchy,
    source: &str,
) -> Option<XenoDiagnostic> {
    let error = configuration_error?;
    let mut diagnostic =
        unsupported_target_type_diagnostic(target, ty, hierarchy, source, |name| name != ty::FILE)?;
    diagnostic.message = format!("{target} cannot represent type '{}': {error}", ty::FILE);
    Some(diagnostic)
}

pub fn required_form_type_diagnostic(
    target: &str,
    configuration_error: Option<&str>,
    ty: &SimpleType,
    hierarchy: &TypeHierarchy,
    source: &str,
) -> Option<XenoDiagnostic> {
    let error = configuration_error?;
    let mut diagnostic =
        unsupported_target_type_diagnostic(target, ty, hierarchy, source, |name| name != ty::FORM)?;
    diagnostic.message = format!("{target} cannot represent type '{}': {error}", ty::FORM);
    Some(diagnostic)
}

/// Editor-side validation shared by generators that require target mappings.
#[derive(Default)]
pub struct FileTypeValidator {
    target: &'static str,
    configuration_error: Option<String>,
    form_error: Option<String>,
    source: String,
    hierarchy: TypeHierarchy,
    annotation_depth: usize,
}

impl FileTypeValidator {
    pub fn with_form_error(mut self, error: Option<String>) -> Self {
        self.form_error = error;
        self
    }

    pub fn new(target: &'static str, configuration_error: Option<String>) -> Self {
        Self {
            target,
            configuration_error,
            ..Self::default()
        }
    }
}

impl<'src> AnalyzerListener<'src> for FileTypeValidator {
    fn set_source(&mut self, source: &str) {
        self.source = source.to_string();
    }

    fn on_before_module(&mut self, scope: &ScopeInfo) {
        self.hierarchy = scope.type_hierarchy.clone();
        self.annotation_depth = 0;
    }

    fn on_simple_type(&mut self, ty: &SimpleType, errors: &mut Vec<XenoDiagnostic>) {
        if self.annotation_depth == 0 {
            if let Some(diagnostic) = required_file_type_diagnostic(
                self.target,
                self.configuration_error.as_deref(),
                ty,
                &self.hierarchy,
                &self.source,
            )
            .or_else(|| {
                required_form_type_diagnostic(
                    self.target,
                    self.form_error.as_deref(),
                    ty,
                    &self.hierarchy,
                    &self.source,
                )
            }) {
                errors.push(diagnostic);
            }
        }
    }

    fn on_before_annotation(
        &mut self,
        _: &TokenData,
        _: &[crate::parser::Expr],
        _: &mut Vec<XenoDiagnostic>,
    ) {
        self.annotation_depth += 1;
    }

    fn on_after_annotation(
        &mut self,
        _: &TokenData,
        _: &[crate::parser::Expr],
        _: &mut Vec<XenoDiagnostic>,
    ) {
        self.annotation_depth = self.annotation_depth.saturating_sub(1);
    }
}

fn simple_type_identifier(ty: &SimpleType) -> Option<&TokenData> {
    match ty.inner() {
        SimpleType::Identifier(identifier, _) | SimpleType::Array(identifier, _) => {
            Some(identifier)
        }
        SimpleType::Literal(_) | SimpleType::Optional(_) => None,
    }
}

fn first_unmapped_target_type(
    ty: &OwnedType,
    hierarchy: &TypeHierarchy,
    mut has_native_mapping: impl FnMut(&str) -> bool,
) -> Option<String> {
    first_unmapped_target_type_inner(ty, hierarchy, &mut has_native_mapping)
}

fn first_unmapped_target_type_inner(
    ty: &OwnedType,
    hierarchy: &TypeHierarchy,
    has_native_mapping: &mut impl FnMut(&str) -> bool,
) -> Option<String> {
    match ty {
        OwnedType::Array(inner) | OwnedType::Optional(inner) => {
            first_unmapped_target_type_inner(inner, hierarchy, has_native_mapping)
        }
        OwnedType::Tuple(items) | OwnedType::Sum(items) | OwnedType::Intersection(items) => items
            .iter()
            .find_map(|item| first_unmapped_target_type_inner(item, hierarchy, has_native_mapping)),
        OwnedType::Set(set) => {
            first_unmapped_target_type_inner(&set.element_type, hierarchy, has_native_mapping)
        }
        OwnedType::Struct(fields) | OwnedType::Enum(fields) => fields.iter().find_map(|field| {
            first_unmapped_target_type_inner(&field.ty, hierarchy, has_native_mapping)
        }),
        OwnedType::Literal(_) | OwnedType::Generic { .. } => None,
        OwnedType::Named { name, arguments } => {
            let is_static = hierarchy
                .get_type(name)
                .is_some_and(|definition| definition.module_path.is_none());
            if is_static && !has_native_mapping(name) {
                return Some(name.clone());
            }
            arguments.iter().find_map(|argument| {
                first_unmapped_target_type_inner(argument, hierarchy, has_native_mapping)
            })
        }
        OwnedType::Qualified {
            module_path,
            name,
            arguments,
        } => {
            if module_path.is_none() && !has_native_mapping(name) {
                return Some(name.clone());
            }
            arguments.iter().find_map(|argument| {
                first_unmapped_target_type_inner(argument, hierarchy, has_native_mapping)
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::semantic::{
        TypeDeclarationInfo,
        XenoType,
    };

    static UNMAPPED: XenoType = XenoType {
        name: "unmapped",
        documentation: None,
        generic_params: None,
        parents: None,
    };

    #[test]
    fn missing_form_mapping_is_independent_of_file_and_ignores_metadata() {
        let mut validator = FileTypeValidator::new("Test", None)
            .with_form_error(Some("configure form_type".into()));
        validator.set_source("form file");
        for ty in crate::semantic::BUILTIN_TYPES {
            validator.hierarchy.insert_semantic_type(ty);
        }
        let name = TokenData::new(0, 4);
        let file = SimpleType::Identifier(TokenData::new(5, 9), None);
        let forms = SimpleType::Array(name, Some(vec![file.clone()]));
        let mut errors = Vec::new();
        validator.on_simple_type(&file, &mut errors);
        validator.on_before_annotation(&name, &[], &mut errors);
        validator.on_simple_type(&forms, &mut errors);
        validator.on_after_annotation(&name, &[], &mut errors);
        assert!(errors.is_empty());
        validator.on_simple_type(&forms, &mut errors);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].location, name);
        assert_eq!(errors[0].severity, XenoDiagSeverity::Err);
        assert!(errors[0].message.contains("configure form_type"));
    }

    #[test]
    fn required_file_mapping_checks_aliases_arrays_and_generic_arguments_only_in_values() {
        let source = "file Alias Box";
        let file = TokenData::new(0, 4);
        let alias = TokenData::new(5, 10);
        let boxed = TokenData::new(11, 14);
        let mut hierarchy = TypeHierarchy::default();
        hierarchy.set_current_module("test");
        hierarchy.register_module("test", Vec::new());
        for ty in crate::semantic::BUILTIN_TYPES {
            hierarchy.insert_semantic_type(ty);
        }
        hierarchy.insert_declaration(
            "test",
            "Alias",
            TypeDeclarationInfo {
                generic_params: Vec::new(),
                parents: vec![OwnedType::named("file")],
                body: OwnedType::named("file"),
                transparent_alias: true,
            },
        );
        for ty in [
            SimpleType::Identifier(file, None),
            SimpleType::Identifier(alias, None),
            SimpleType::Array(alias, None),
            SimpleType::Optional(Box::new(SimpleType::Identifier(file, None))),
            SimpleType::Identifier(boxed, Some(vec![SimpleType::Identifier(file, None)])),
        ] {
            let diagnostic = required_file_type_diagnostic(
                "Test",
                Some("configure file_type"),
                &ty,
                &hierarchy,
                source,
            )
            .unwrap();
            assert_eq!(diagnostic.severity, XenoDiagSeverity::Err);
            assert_eq!(
                diagnostic.message,
                "Test cannot represent type 'file': configure file_type"
            );
            assert!(required_file_type_diagnostic("Test", None, &ty, &hierarchy, source).is_none());
        }
        let mut validator = FileTypeValidator::new("Test", Some("configure file_type".into()));
        validator.set_source(source);
        validator.hierarchy = hierarchy;
        let mut errors = Vec::new();
        let ty = SimpleType::Identifier(alias, None);
        validator.on_before_annotation(&file, &[], &mut errors);
        validator.on_simple_type(&ty, &mut errors);
        assert!(errors.is_empty());
        validator.on_after_annotation(&file, &[], &mut errors);
        validator.on_simple_type(&ty, &mut errors);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].location, alias);
    }

    #[test]
    fn reports_resolved_unmapped_alias_at_the_source_identifier() {
        let fixture_source = "Alias";
        let alias = TokenData::new(0, 5);
        let ty = SimpleType::Identifier(alias, None);
        let mut hierarchy = TypeHierarchy::default();
        hierarchy.set_current_module("test");
        hierarchy.register_module("test", Vec::new());
        hierarchy.insert_semantic_type(&UNMAPPED);
        hierarchy.insert_declaration(
            "test",
            "Alias",
            TypeDeclarationInfo {
                generic_params: Vec::new(),
                parents: vec![OwnedType::named("unmapped")],
                body: OwnedType::named("unmapped"),
                transparent_alias: true,
            },
        );

        let diagnostic =
            unsupported_target_type_diagnostic("Target", &ty, &hierarchy, fixture_source, |_| {
                false
            })
            .expect("the resolved static type has no native mapping");

        assert_eq!(diagnostic.location.text(fixture_source), "Alias");
        assert_eq!(diagnostic.location.line(fixture_source), 0);
        assert_eq!(diagnostic.location.column(fixture_source), 0);
        assert_eq!(
            diagnostic.message,
            "Target cannot represent type 'unmapped' because it has no native mapping."
        );
        assert_eq!(diagnostic.severity, XenoDiagSeverity::Err);
    }

    #[test]
    fn accepts_mapped_static_types_and_source_declarations() {
        let fixture_source = "unmapped SourceType";
        let mapped = TokenData::new(0, 8);
        let source = TokenData::new(9, 19);
        let mut hierarchy = TypeHierarchy::default();
        hierarchy.set_current_module("test");
        hierarchy.register_module("test", Vec::new());
        hierarchy.insert_semantic_type(&UNMAPPED);
        hierarchy.insert_declaration(
            "test",
            "SourceType",
            TypeDeclarationInfo {
                generic_params: Vec::new(),
                parents: vec![OwnedType::named("unmapped")],
                body: OwnedType::named("unmapped"),
                transparent_alias: false,
            },
        );

        assert!(unsupported_target_type_diagnostic(
            "Target",
            &SimpleType::Identifier(mapped, None),
            &hierarchy,
            fixture_source,
            |name| name == "unmapped",
        )
        .is_none());
        assert!(unsupported_target_type_diagnostic(
            "Target",
            &SimpleType::Identifier(source, None),
            &hierarchy,
            fixture_source,
            |_| false,
        )
        .is_none());
    }

    #[test]
    fn accepts_utility_results_when_their_nested_types_are_mapped() {
        let fixture_source = "Pick User \"id\"";
        let pick = TokenData::new(0, 4);
        let user = TokenData::new(5, 9);
        let key = TokenData::new(10, 14);
        let mut hierarchy = TypeHierarchy::default();
        hierarchy.set_current_module("test");
        hierarchy.register_module("test", Vec::new());
        for semantic_type in crate::semantic::BUILTIN_TYPES {
            hierarchy.insert_semantic_type(semantic_type);
        }
        hierarchy.insert_declaration(
            "test",
            "User",
            TypeDeclarationInfo {
                generic_params: Vec::new(),
                parents: vec![OwnedType::named("Dict")],
                body: OwnedType::Struct(vec![crate::semantic::OwnedField {
                    name: "id".to_string(),
                    ty: OwnedType::named("string"),
                    documentation: None,
                }]),
                transparent_alias: false,
            },
        );
        let ty = SimpleType::Identifier(
            pick,
            Some(vec![
                SimpleType::Identifier(user, None),
                SimpleType::Literal(crate::parser::Literal::String("id".to_string(), key)),
            ]),
        );

        assert!(unsupported_target_type_diagnostic(
            "Target",
            &ty,
            &hierarchy,
            fixture_source,
            |name| { matches!(name, "string" | "Dict") }
        )
        .is_none());
    }
}
