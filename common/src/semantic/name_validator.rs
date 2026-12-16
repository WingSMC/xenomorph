use crate::parser::{
    Declaration,
    Expr,
    SimpleType,
};
use crate::semantic::{
    annotation_names as ann,
    simple_to_owned_type,
    AnalyzerListener,
    OwnedType,
    ScopeInfo,
};
use crate::{
    TokenData,
    XenoDiagnostic,
};
use std::collections::HashMap;

/// Reports unknown type identifiers and unknown annotation names.
pub struct NameValidator<'context> {
    scope: &'context ScopeInfo,
    source: &'context str,
    generic_params: HashMap<String, Option<String>>,
    /// Depth of `usetype` annotations being walked. Their arguments name
    /// target-language types, so they are not xenomorph names.
    opaque_depth: usize,
}

impl<'context> NameValidator<'context> {
    pub fn new(scope: &'context ScopeInfo, source: &'context str) -> Self {
        Self {
            scope,
            source,
            generic_params: HashMap::new(),
            opaque_depth: 0,
        }
    }

    fn validate_known_type(&self, name: &TokenData, errors: &mut Vec<XenoDiagnostic>) -> bool {
        if self.scope.has_type(name.text(self.source))
            || self.generic_params.contains_key(name.text(self.source))
        {
            true
        } else {
            errors.push(XenoDiagnostic {
                tags: vec![],
                location: (*name),
                message: format!("Unknown type '{}'", name.text(self.source)),
                severity: crate::XenoDiagSeverity::Err,
            });
            false
        }
    }

    fn validate_known_constraint(
        &self,
        name: &TokenData,
        errors: &mut Vec<XenoDiagnostic>,
    ) -> bool {
        if self.scope.has_constraint(name.text(self.source)) {
            true
        } else {
            errors.push(XenoDiagnostic {
                tags: vec![],
                location: (*name),
                message: format!("Unknown type or trait '{}'", name.text(self.source)),
                severity: crate::XenoDiagSeverity::Err,
            });
            false
        }
    }

    fn resolved_argument(&self, argument: &SimpleType) -> OwnedType {
        self.resolve_generic_references(simple_to_owned_type(argument, self.source))
    }

    fn resolve_generic_references(&self, candidate: OwnedType) -> OwnedType {
        match candidate {
            OwnedType::Named { name, arguments } if arguments.is_empty() => {
                if let Some(constraint) = self.generic_params.get(&name) {
                    OwnedType::Generic {
                        name,
                        constraint: constraint.clone(),
                        constraint_scope: Some(self.scope.module_path.clone()),
                    }
                } else {
                    OwnedType::named(name)
                }
            }
            OwnedType::Named { name, arguments } => OwnedType::Named {
                name,
                arguments: arguments
                    .into_iter()
                    .map(|argument| self.resolve_generic_references(argument))
                    .collect(),
            },
            OwnedType::Qualified {
                module_path,
                name,
                arguments,
            } => OwnedType::Qualified {
                module_path,
                name,
                arguments: arguments
                    .into_iter()
                    .map(|argument| self.resolve_generic_references(argument))
                    .collect(),
            },
            OwnedType::Array(inner) => {
                OwnedType::Array(Box::new(self.resolve_generic_references(*inner)))
            }
            OwnedType::Optional(inner) => {
                OwnedType::Optional(Box::new(self.resolve_generic_references(*inner)))
            }
            OwnedType::Tuple(items) => OwnedType::Tuple(
                items
                    .into_iter()
                    .map(|item| self.resolve_generic_references(item))
                    .collect(),
            ),
            OwnedType::Set(mut set) => {
                set.element_type = Box::new(self.resolve_generic_references(*set.element_type));
                OwnedType::Set(set)
            }
            OwnedType::Struct(fields) => OwnedType::Struct(
                fields
                    .into_iter()
                    .map(|mut field| {
                        field.ty = self.resolve_generic_references(field.ty);
                        field
                    })
                    .collect(),
            ),
            OwnedType::Enum(variants) => OwnedType::Enum(
                variants
                    .into_iter()
                    .map(|mut variant| {
                        variant.ty = self.resolve_generic_references(variant.ty);
                        variant
                    })
                    .collect(),
            ),
            OwnedType::Sum(items) => OwnedType::Sum(
                items
                    .into_iter()
                    .map(|item| self.resolve_generic_references(item))
                    .collect(),
            ),
            OwnedType::Intersection(items) => OwnedType::Intersection(
                items
                    .into_iter()
                    .map(|item| self.resolve_generic_references(item))
                    .collect(),
            ),
            OwnedType::Literal(_) | OwnedType::Generic { .. } => candidate,
        }
    }

    fn validate_specialization(
        &self,
        name: &TokenData,
        arguments: Option<&[SimpleType]>,
        errors: &mut Vec<XenoDiagnostic>,
    ) {
        if !self.validate_known_type(name, errors) {
            return;
        }

        let Some(parameters) = self.scope.generic_parameters(name.text(self.source)) else {
            return;
        };
        let arguments = arguments.unwrap_or(&[]);
        if parameters.len() != arguments.len() {
            errors.push(XenoDiagnostic {
                tags: vec![],
                location: (*name),
                message: format!(
                    "Type '{}' expects {} generic argument(s), got {}.",
                    name.text(self.source),
                    parameters.len(),
                    arguments.len()
                ),
                severity: crate::XenoDiagSeverity::Err,
            });
            return;
        }

        let mut constraints_are_valid = true;
        for (parameter, argument) in parameters.iter().zip(arguments) {
            let Some(constraint) = parameter.constraint.as_deref() else {
                continue;
            };
            let candidate = self.resolved_argument(argument);
            if !self.scope.satisfies_constraint(
                &candidate,
                constraint,
                parameter.constraint_scope.as_deref(),
            ) {
                constraints_are_valid = false;
                errors.push(XenoDiagnostic {
                    tags: vec![],
                    location: argument.get_last_token(),
                    message: format!(
                        "Generic argument '{}' for '{}.{}' does not satisfy constraint '{}'.",
                        candidate.display_name(),
                        name.text(self.source),
                        parameter.name,
                        constraint
                    ),
                    severity: crate::XenoDiagSeverity::Err,
                });
            }
        }

        if constraints_are_valid {
            let candidate = OwnedType::Named {
                name: name.text(self.source).to_string(),
                arguments: arguments
                    .iter()
                    .map(|argument| self.resolved_argument(argument))
                    .collect(),
            };
            if let Err(error) = self.scope.type_hierarchy.evaluate_type(&candidate) {
                errors.push(XenoDiagnostic {
                    tags: vec![],
                    location: (*name),
                    message: error.to_string(),
                    severity: crate::XenoDiagSeverity::Err,
                });
            }
        }
    }
}

impl<'src, 'context> AnalyzerListener<'src> for NameValidator<'context> {
    fn on_before_decl(&mut self, declaration: &Declaration, errors: &mut Vec<XenoDiagnostic>) {
        self.generic_params.clear();
        if let Declaration::Type { generics, .. } = declaration {
            for (name, constraint) in generics.as_deref().unwrap_or(&[]) {
                if let Some(constraint) = constraint {
                    self.validate_known_constraint(constraint, errors);
                }
                self.generic_params.insert(
                    name.text(self.source).to_string(),
                    constraint.map(|constraint| constraint.text(self.source).to_string()),
                );
            }
        }
    }

    fn on_after_decl(&mut self, _declaration: &Declaration, _errors: &mut Vec<XenoDiagnostic>) {
        self.generic_params.clear();
    }

    fn on_simple_type(&mut self, ty: &SimpleType, errors: &mut Vec<XenoDiagnostic>) {
        if self.opaque_depth > 0 {
            return;
        }
        match ty.inner() {
            SimpleType::Identifier(id, arguments) | SimpleType::Array(id, arguments) => {
                if !self.validate_known_type(id, errors) {
                    return;
                }

                if self.generic_params.contains_key(id.text(self.source)) {
                    if arguments.is_some() {
                        errors.push(XenoDiagnostic {
                            tags: vec![],
                            location: (*id),
                            message: format!(
                                "Generic parameter '{}' cannot take arguments.",
                                id.text(self.source)
                            ),
                            severity: crate::XenoDiagSeverity::Err,
                        });
                    }
                } else {
                    self.validate_specialization(id, arguments.as_deref(), errors);
                }
            }
            SimpleType::Literal(_) | SimpleType::Optional(_) => {}
        }
    }

    fn on_before_annotation(
        &mut self,
        name: &TokenData,
        _args: &[Expr],
        errors: &mut Vec<XenoDiagnostic>,
    ) {
        let text = name.text(self.source);
        if text.rsplit("::").next() == Some(ann::USETYPE) {
            self.opaque_depth += 1;
        }
        if !self.scope.has_annotation(text) {
            errors.push(XenoDiagnostic {
                tags: vec![],
                location: (*name),
                message: format!("Unknown annotation '@{}'", text),
                severity: crate::XenoDiagSeverity::Warn,
            });
        }
    }

    fn on_after_annotation(
        &mut self,
        name: &TokenData,
        _args: &[Expr],
        _errors: &mut Vec<XenoDiagnostic>,
    ) {
        let text = name.text(self.source);
        if text.rsplit("::").next() == Some(ann::USETYPE) {
            self.opaque_depth -= 1;
        }
    }
}
