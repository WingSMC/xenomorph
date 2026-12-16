use crate::parser::{
    Expr,
    XenoType,
};
use crate::semantic::{
    annotation_names as ann,
    AnalyzerListener,
};
use crate::{
    TokenData,
    XenoDiagnostic,
};

#[derive(Clone, Copy, PartialEq)]
enum IfChainState {
    None,
    AfterIf,
    AfterElse,
}

/// Validates that @elseif / @else only appear after @if or @elseif.
/// Uses a stack so chain state is scoped per type (expression list).
pub struct IfChainValidator<'context> {
    source: &'context str,
    stack: Vec<IfChainState>,
    annotation_depth: usize,
}

impl<'context> IfChainValidator<'context> {
    pub fn new(source: &'context str) -> Self {
        Self {
            source,
            stack: Vec::new(),
            annotation_depth: 0,
        }
    }
    fn current(&self) -> IfChainState {
        self.stack.last().copied().unwrap_or(IfChainState::None)
    }
    fn set(&mut self, s: IfChainState) {
        if let Some(top) = self.stack.last_mut() {
            *top = s;
        }
    }
}

// ── Built-in listeners ──────────────────────────────────────────────

impl<'src, 'context> AnalyzerListener<'src> for IfChainValidator<'context> {
    fn on_before_type(&mut self, _exprs: &XenoType, _errors: &mut Vec<XenoDiagnostic>) {
        self.stack.push(IfChainState::None);
    }

    fn on_after_type(&mut self, _exprs: &XenoType, _errors: &mut Vec<XenoDiagnostic>) {
        self.stack.pop();
    }

    fn on_before_annotation(
        &mut self,
        name: &TokenData,
        _args: &[Expr],
        errors: &mut Vec<XenoDiagnostic>,
    ) {
        if self.annotation_depth == 0 {
            match name.text(self.source) {
                ann::IF => self.set(IfChainState::AfterIf),
                ann::ELSEIF => match self.current() {
                    IfChainState::AfterIf => {}
                    _ => {
                        errors.push(XenoDiagnostic {
                            tags: vec![],
                            location: (*name),
                            message: format!(
                                "'@{0}' must follow an '@{1}' or another '@{0}'.",
                                ann::ELSEIF,
                                ann::IF
                            ),
                            severity: crate::XenoDiagSeverity::Err,
                        });
                        self.set(IfChainState::None);
                    }
                },
                ann::ELSE => match self.current() {
                    IfChainState::AfterIf => self.set(IfChainState::AfterElse),
                    _ => {
                        errors.push(XenoDiagnostic {
                            tags: vec![],
                            location: (*name),
                            message: format!(
                                "'@{}' must follow an '@{}' or '@{}'.",
                                ann::ELSE,
                                ann::IF,
                                ann::ELSEIF
                            ),
                            severity: crate::XenoDiagSeverity::Err,
                        });
                        self.set(IfChainState::None);
                    }
                },
                _ => self.set(IfChainState::None),
            }
        }
        self.annotation_depth += 1;
    }

    fn on_after_annotation(
        &mut self,
        _name: &TokenData,
        _args: &[Expr],
        _errors: &mut Vec<XenoDiagnostic>,
    ) {
        self.annotation_depth = self.annotation_depth.saturating_sub(1);
    }
}

#[cfg(test)]
mod tests {
    use crate::lexer::Lexer;
    use crate::parser::{
        Declaration,
        Parser,
    };
    use crate::semantic::AnalyzerListener;
    use crate::test_strings::parser as source;
    use crate::XenoDiagSeverity;

    use super::IfChainValidator;

    fn validate(src: &str) -> Vec<String> {
        let tokens = Lexer::tokenize(src).expect("source must lex");
        let (ast, parser_diagnostics) = Parser::parse(&tokens, src);
        assert!(
            !parser_diagnostics
                .iter()
                .any(|diagnostic| diagnostic.severity == XenoDiagSeverity::Err),
            "source must parse: {parser_diagnostics:#?}"
        );

        let mut validator = IfChainValidator::new(src);
        let mut diagnostics = Vec::new();
        for declaration in &ast {
            if let Declaration::Type { ty, .. } = declaration {
                validator.on_before_type(ty, &mut diagnostics);
                for annotation in &ty.1 {
                    validator.on_before_annotation(
                        &annotation.ident,
                        &annotation.params,
                        &mut diagnostics,
                    );
                    for parameter in &annotation.params {
                        if let crate::parser::Expr::Annotation(nested) = parameter {
                            validator.on_before_annotation(
                                &nested.ident,
                                &nested.params,
                                &mut diagnostics,
                            );
                            validator.on_after_annotation(
                                &nested.ident,
                                &nested.params,
                                &mut diagnostics,
                            );
                        }
                    }
                    validator.on_after_annotation(
                        &annotation.ident,
                        &annotation.params,
                        &mut diagnostics,
                    );
                }
                validator.on_after_type(ty, &mut diagnostics);
            }
        }
        diagnostics
            .into_iter()
            .map(|diagnostic| diagnostic.message)
            .collect()
    }

    #[test]
    fn nested_annotation_arguments_do_not_break_if_else_chains() {
        assert!(validate(&source::if_else_with_nested_annotation()).is_empty());
    }

    #[test]
    fn else_without_if_is_rejected() {
        let source = source::else_without_if();
        let diagnostics = validate(&source);
        assert_eq!(diagnostics.len(), 1);
        assert!(diagnostics[0].contains("must follow"));
    }
}
