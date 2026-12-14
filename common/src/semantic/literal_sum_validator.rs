use std::collections::HashSet;

use crate::parser::{
    Declaration,
    SimpleType,
    Type,
    XenoType,
};
use crate::semantic::{
    simple_to_owned_type,
    AnalyzerListener,
    LiteralMember,
    ScopeInfo,
};
use crate::{
    XenoDiagSeverity,
    XenoDiagnostic,
};

/// Rejects literals that appear more than once in a literal sum. A literal
/// reached through several members from the same declaration (a dependency
/// diamond) is the same member and is accepted.
pub struct LiteralSumValidator<'context> {
    scope: &'context ScopeInfo,
    source: &'context str,
    generic_params: HashSet<String>,
}

impl<'context> LiteralSumValidator<'context> {
    pub fn new(scope: &'context ScopeInfo, source: &'context str) -> Self {
        Self {
            scope,
            source,
            generic_params: HashSet::new(),
        }
    }

    fn members(&self, index: usize, item: &SimpleType) -> Option<Vec<LiteralMember>> {
        if let SimpleType::Identifier(name, _) = item.inner() {
            if self.generic_params.contains(name.text(self.source)) {
                return None;
            }
        }
        let members = self
            .scope
            .type_hierarchy
            .literal_members(&simple_to_owned_type(item, self.source))?;
        Some(
            members
                .into_iter()
                .map(|member| match member.declaration {
                    None => LiteralMember { index, ..member },
                    Some(_) => member,
                })
                .collect(),
        )
    }
}

impl<'src, 'context> AnalyzerListener<'src> for LiteralSumValidator<'context> {
    fn on_before_decl(&mut self, declaration: &Declaration, _errors: &mut Vec<XenoDiagnostic>) {
        self.generic_params.clear();
        if let Declaration::Type { generics, .. } = declaration {
            self.generic_params.extend(
                generics
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .map(|(name, _)| name.text(self.source).to_string()),
            );
        }
    }

    fn on_before_type(&mut self, (ty, _): &XenoType, errors: &mut Vec<XenoDiagnostic>) {
        let Type::Sum(items) = ty else {
            return;
        };
        let mut seen: Vec<LiteralMember> = Vec::new();
        for (index, item) in items.iter().enumerate() {
            let Some(members) = self.members(index, item) else {
                continue;
            };
            // Duplicates inside one member are reported at that member's own declaration.
            let mut reported = false;
            for member in &members {
                let Some(previous) = seen.iter().find(|previous| {
                    previous.value.same_constant_value(&member.value)
                        && (previous.declaration != member.declaration
                            || previous.index != member.index)
                }) else {
                    continue;
                };
                if reported {
                    continue;
                }
                reported = true;
                let via = previous
                    .declaration
                    .as_ref()
                    .map(|(_, name)| format!(" via '{name}'"))
                    .unwrap_or_default();
                errors.push(XenoDiagnostic {
                    tags: vec![],
                    location: item.get_last_token(),
                    message: format!(
                        "Literal '{}' is already part of this sum{via}.",
                        member.value.display_name()
                    ),
                    severity: XenoDiagSeverity::Err,
                });
            }
            seen.extend(members);
        }
    }
}
