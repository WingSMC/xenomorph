use std::collections::HashMap;

use xenomorph_common::module::types::DeclarationInfo;
use xenomorph_common::parser::{
    Annotation,
    Declaration,
    Expr,
    SimpleType,
    Type,
};
use xenomorph_common::semantic::{
    OwnedField,
    OwnedType,
};
use xenomorph_common::TokenData;

/// A workspace declaration that hover can unfold, with its source annotations.
pub struct Unfoldable {
    pub info: DeclarationInfo,
    pub annotations: String,
}

/// Renders declaration bodies with referenced workspace types unfolded a
/// limited number of levels deep.
pub struct Unfolder<'a> {
    resolve: &'a dyn Fn(&str, &str) -> Option<Unfoldable>,
    /// Whether a workspace type stayed folded at the depth limit.
    pub folded: bool,
    stack: Vec<(String, String)>,
}

impl<'a> Unfolder<'a> {
    pub fn new(resolve: &'a dyn Fn(&str, &str) -> Option<Unfoldable>) -> Self {
        Self {
            resolve,
            folded: false,
            stack: Vec::new(),
        }
    }

    pub fn body(&mut self, info: &DeclarationInfo, arguments: &[String], depth: usize) -> String {
        let params = generic_substitutions(info, arguments, 0);
        self.stack
            .push((info.module_path.clone(), info.name.clone()));
        let body = self.render(&info.semantic.body, &info.module_path, &params, depth, 0);
        self.stack.pop();
        body
    }

    fn render(
        &mut self,
        ty: &OwnedType,
        module: &str,
        params: &Params,
        depth: usize,
        indent: usize,
    ) -> String {
        let list = |this: &mut Self, items: &[OwnedType]| {
            items
                .iter()
                .map(|item| this.render(item, module, params, depth, indent))
                .collect::<Vec<_>>()
                .join(", ")
        };
        match ty {
            OwnedType::Named { name, arguments } => {
                match params.get(name).filter(|_| arguments.is_empty()) {
                    Some(substitution) => reindent(substitution, indent),
                    None => self.named(name, arguments, module, params, depth, indent),
                }
            }
            OwnedType::Qualified {
                module_path,
                name,
                arguments,
            } => {
                let name = module_path
                    .as_deref()
                    .map_or_else(|| name.clone(), |path| format!("{path}::{name}"));
                match arguments.is_empty() {
                    true => name,
                    false => format!("{name}<{}>", list(self, arguments)),
                }
            }
            OwnedType::Array(inner) => {
                format!("{}[]", self.render(inner, module, params, depth, indent))
            }
            OwnedType::Optional(inner) => {
                format!("?{}", self.render(inner, module, params, depth, indent))
            }
            OwnedType::Literal(literal) => literal.display_name(),
            OwnedType::Tuple(items) => format!("[{}]", list(self, items)),
            OwnedType::Set(set) => {
                let element = set
                    .element_type
                    .as_deref()
                    .map(|element| {
                        format!("<{}>", self.render(element, module, params, depth, indent))
                    })
                    .unwrap_or_default();
                let values = set.values.as_ref().map_or_else(String::new, |values| {
                    let values = values.iter().map(|value| value.display_name());
                    format!("[{}]", values.collect::<Vec<_>>().join(", "))
                });
                format!("set{element}{values}")
            }
            OwnedType::Struct(fields) => self.fields("", fields, module, params, depth, indent),
            OwnedType::Enum(fields) => self.fields("enum ", fields, module, params, depth, indent),
            OwnedType::Sum(items) => self.members("|", items, module, params, depth, indent),
            OwnedType::Intersection(items) => {
                self.members("&", items, module, params, depth, indent)
            }
            OwnedType::Generic { name, .. } => params
                .get(name)
                .map_or_else(|| name.clone(), |value| reindent(value, indent)),
        }
    }

    fn named(
        &mut self,
        name: &str,
        arguments: &[OwnedType],
        module: &str,
        params: &Params,
        depth: usize,
        indent: usize,
    ) -> String {
        let target = (self.resolve)(module, name).filter(|target| {
            let key = (target.info.module_path.clone(), target.info.name.clone());
            !self.stack.contains(&key)
        });
        let target = match target {
            Some(target) if depth > 0 => target,
            target => {
                self.folded |= target.is_some();
                let arguments = arguments
                    .iter()
                    .map(|argument| self.render(argument, module, params, depth, indent))
                    .collect::<Vec<_>>();
                return match arguments.is_empty() {
                    true => name.to_string(),
                    false => format!("{name}<{}>", arguments.join(", ")),
                };
            }
        };

        // Arguments are substituted inside the unfolded body, one level deeper.
        let arguments = arguments
            .iter()
            .map(|argument| self.render(argument, module, params, depth - 1, indent))
            .collect::<Vec<_>>();
        let target_params = generic_substitutions(&target.info, &arguments, indent);
        self.stack
            .push((target.info.module_path.clone(), target.info.name.clone()));
        let body = self.render(
            &target.info.semantic.body,
            &target.info.module_path,
            &target_params,
            depth - 1,
            indent,
        );
        self.stack.pop();
        match target.annotations.is_empty() {
            true => body,
            false => format!("{body} {}", target.annotations),
        }
    }

    fn fields(
        &mut self,
        prefix: &str,
        fields: &[OwnedField],
        module: &str,
        params: &Params,
        depth: usize,
        indent: usize,
    ) -> String {
        if fields.is_empty() {
            return format!("{prefix}{{}}");
        }
        let pad = " ".repeat(indent + 2);
        let fields = fields
            .iter()
            .map(|field| {
                let ty = self.render(&field.ty, module, params, depth, indent + 2);
                format!("{pad}{}:{}{ty},", field.name, separator(&ty))
            })
            .collect::<Vec<_>>()
            .join("\n");
        format!("{prefix}{{\n{fields}\n{}}}", " ".repeat(indent))
    }

    fn members(
        &mut self,
        operator: &str,
        items: &[OwnedType],
        module: &str,
        params: &Params,
        depth: usize,
        indent: usize,
    ) -> String {
        let inner = indent + 2;
        let items = items
            .iter()
            .map(|item| self.render(item, module, params, depth, inner))
            .collect::<Vec<_>>();
        if items.iter().any(|item| item.contains('\n')) {
            let pad = " ".repeat(inner);
            return items
                .iter()
                .map(|item| format!("\n{pad}{operator} {item}"))
                .collect();
        }
        format!("{operator} {}", items.join(&format!(" {operator} ")))
    }
}

/// Generic parameter values with the indent they were rendered at.
type Params = HashMap<String, (String, usize)>;

/// Maps generic parameters to supplied arguments; missing ones keep their name.
fn generic_substitutions(info: &DeclarationInfo, arguments: &[String], indent: usize) -> Params {
    info.semantic
        .generic_params
        .iter()
        .enumerate()
        .map(|(index, param)| {
            let value = arguments.get(index).unwrap_or(&param.name).clone();
            (param.name.clone(), (value, indent))
        })
        .collect()
}

/// Shifts a substituted multi-line value to the indent where it is inserted.
fn reindent((value, rendered_at): &(String, usize), indent: usize) -> String {
    match indent.checked_sub(*rendered_at) {
        Some(shift) if shift > 0 => value.replace('\n', &format!("\n{}", " ".repeat(shift))),
        _ => value.clone(),
    }
}

/// Multi-line member lists start on their own line.
fn separator(text: &str) -> &'static str {
    if text.starts_with('\n') {
        ""
    } else {
        " "
    }
}

/// The declaration's own annotations as source-like text.
pub fn format_declaration_annotations(declaration: &Declaration, source: &str) -> String {
    let Declaration::Type { ty, .. } = declaration else {
        return String::new();
    };
    ty.1.iter()
        .map(|annotation| format_annotation(annotation, &HashMap::new(), source))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Finds the generic arguments attached to the exact type reference under the
/// cursor and converts them to source-like Xenomorph text.
pub fn type_arguments_at_token(
    ast: &[Declaration],
    target: &TokenData,
    source: &str,
) -> Option<Vec<String>> {
    ast.iter().find_map(|declaration| match declaration {
        Declaration::Type { ty, .. } => find_arguments_in_xeno_type(ty, target, source),
        Declaration::Import { .. } | Declaration::Custom { .. } => None,
    })
}

/// Formats one declaration layer for hover display. Supplied generic arguments
/// replace the declaration's generic parameters throughout the rendered body.
/// `body` replaces the rendered body, e.g. with an unfolded one.
pub fn format_type_declaration(
    declaration: &Declaration,
    supplied_arguments: &[String],
    source: &str,
    body: Option<&str>,
) -> Option<String> {
    let Declaration::Type {
        name, generics, ty, ..
    } = declaration
    else {
        return None;
    };

    let generics = generics.as_deref().unwrap_or(&[]);
    let substitutions = generics
        .iter()
        .zip(supplied_arguments)
        .map(|((name, _), argument)| (name.text(source), argument.as_str()))
        .collect::<HashMap<_, _>>();

    let generic_display = format_declaration_generics(generics, supplied_arguments, source);
    let body = body.map_or_else(
        || format_type(&ty.0, &substitutions, source),
        str::to_string,
    );
    let annotations = if ty.1.is_empty() {
        String::new()
    } else {
        format!(
            " {}",
            ty.1.iter()
                .map(|annotation| format_annotation(annotation, &substitutions, source))
                .collect::<Vec<_>>()
                .join(" ")
        )
    };

    Some(format!(
        "type {}{generic_display} ={}{body}{annotations};",
        name.text(source),
        separator(&body)
    ))
}

fn format_declaration_generics(
    generics: &[(TokenData, Option<TokenData>)],
    supplied_arguments: &[String],
    source: &str,
) -> String {
    if generics.is_empty() {
        return String::new();
    }

    format!(
        "<{}>",
        generics
            .iter()
            .enumerate()
            .map(|(index, (name, constraint))| {
                supplied_arguments.get(index).cloned().unwrap_or_else(|| {
                    constraint.map_or_else(
                        || name.text(source).to_string(),
                        |constraint| format!("{}: {}", name.text(source), constraint.text(source)),
                    )
                })
            })
            .collect::<Vec<_>>()
            .join(", ")
    )
}

fn find_arguments_in_xeno_type(
    ty: &(Type, Vec<Annotation>),
    target: &TokenData,
    source: &str,
) -> Option<Vec<String>> {
    find_arguments_in_type(&ty.0, target, source).or_else(|| {
        ty.1.iter()
            .find_map(|annotation| find_arguments_in_annotation(annotation, target, source))
    })
}

fn find_arguments_in_type(ty: &Type, target: &TokenData, source: &str) -> Option<Vec<String>> {
    match ty {
        Type::Simple(simple) => find_arguments_in_simple_type(simple, target, source),
        Type::Tuple(items) | Type::Sum(items) | Type::Intersection(items) => items
            .iter()
            .find_map(|simple| find_arguments_in_simple_type(simple, target, source)),
        Type::Set(set) => set
            .element_type
            .as_ref()
            .and_then(|element| find_arguments_in_simple_type(element, target, source)),
        Type::Struct(fields) | Type::Enum(fields) => fields
            .iter()
            .find_map(|(_, simple, _)| find_arguments_in_simple_type(simple, target, source)),
    }
}

fn find_arguments_in_simple_type(
    simple: &SimpleType,
    target: &TokenData,
    source: &str,
) -> Option<Vec<String>> {
    let (identifier, arguments) = match simple.inner() {
        SimpleType::Identifier(identifier, arguments)
        | SimpleType::Array(identifier, arguments) => (identifier, arguments.as_deref()),
        SimpleType::Literal(_) | SimpleType::Optional(_) => return None,
    };

    if same_token(identifier, target) {
        return Some(
            arguments
                .unwrap_or(&[])
                .iter()
                .map(|argument| format_simple_type(argument, &HashMap::new(), source))
                .collect(),
        );
    }

    arguments
        .unwrap_or(&[])
        .iter()
        .find_map(|argument| find_arguments_in_simple_type(argument, target, source))
}

fn find_arguments_in_annotation(
    annotation: &Annotation,
    target: &TokenData,
    source: &str,
) -> Option<Vec<String>> {
    annotation
        .params
        .iter()
        .find_map(|expression| match expression {
            Expr::Regex(_) => None,
            Expr::Annotation(annotation) => {
                find_arguments_in_annotation(annotation, target, source)
            }
            Expr::Type(ty) => find_arguments_in_type(ty, target, source),
        })
}

fn same_token(left: &TokenData, right: &TokenData) -> bool {
    left == right
}

fn format_type(ty: &Type, substitutions: &HashMap<&str, &str>, source: &str) -> String {
    match ty {
        Type::Simple(simple) => format_simple_type(simple, substitutions, source),
        Type::Tuple(items) => format!(
            "[{}]",
            format_simple_types(items, substitutions, ", ", source)
        ),
        Type::Set(set) => {
            let element = set
                .element_type
                .as_ref()
                .map(|element| format!("<{}>", format_simple_type(element, substitutions, source)))
                .unwrap_or_default();
            let values = set.values.as_ref().map_or_else(String::new, |values| {
                format!(
                    "[{}]",
                    values
                        .iter()
                        .map(|literal| literal.source_text(source))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            });
            format!("set{element}{values}")
        }
        Type::Struct(fields) => format_fields("", fields, substitutions, source),
        Type::Enum(fields) => format_fields("enum ", fields, substitutions, source),
        Type::Sum(items) => format!(
            "| {}",
            format_simple_types(items, substitutions, " | ", source)
        ),
        Type::Intersection(items) => {
            format!(
                "& {}",
                format_simple_types(items, substitutions, " & ", source)
            )
        }
    }
}

fn format_fields(
    prefix: &str,
    fields: &[xenomorph_common::parser::KeyValExpr],
    substitutions: &HashMap<&str, &str>,
    source: &str,
) -> String {
    if fields.is_empty() {
        return format!("{prefix}{{}}");
    }

    let fields = fields
        .iter()
        .map(|(name, ty, _)| {
            format!(
                "  {}: {},",
                name.text(source),
                format_simple_type(ty, substitutions, source)
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!("{prefix}{{\n{fields}\n}}")
}

fn format_simple_types(
    types: &[SimpleType],
    substitutions: &HashMap<&str, &str>,
    separator: &str,
    source: &str,
) -> String {
    types
        .iter()
        .map(|ty| format_simple_type(ty, substitutions, source))
        .collect::<Vec<_>>()
        .join(separator)
}

fn format_simple_type(
    ty: &SimpleType,
    substitutions: &HashMap<&str, &str>,
    source: &str,
) -> String {
    match ty {
        SimpleType::Optional(inner) => {
            format!("?{}", format_simple_type(inner, substitutions, source))
        }
        SimpleType::Literal(literal) => literal.source_text(source),
        SimpleType::Identifier(identifier, arguments) => format_named_type(
            identifier.text(source),
            arguments.as_deref(),
            substitutions,
            source,
        ),
        SimpleType::Array(identifier, arguments) => format!(
            "{}[]",
            format_named_type(
                identifier.text(source),
                arguments.as_deref(),
                substitutions,
                source
            )
        ),
    }
}

fn format_named_type(
    name: &str,
    arguments: Option<&[SimpleType]>,
    substitutions: &HashMap<&str, &str>,
    source: &str,
) -> String {
    if arguments.is_none() {
        if let Some(substitution) = substitutions.get(name) {
            return (*substitution).to_string();
        }
    }

    match arguments {
        None => name.to_string(),
        Some(arguments) => format!(
            "{name}<{}>",
            format_simple_types(arguments, substitutions, ", ", source)
        ),
    }
}

fn format_annotation(
    annotation: &Annotation,
    substitutions: &HashMap<&str, &str>,
    source: &str,
) -> String {
    if annotation.params.is_empty() {
        return format!("@{}", annotation.ident.text(source));
    }

    format!(
        "@{}({})",
        annotation.ident.text(source),
        annotation
            .params
            .iter()
            .map(|expression| format_expression(expression, substitutions, source))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

fn format_expression(
    expression: &Expr,
    substitutions: &HashMap<&str, &str>,
    source: &str,
) -> String {
    match expression {
        Expr::Regex(token) => token.text(source).to_string(),
        Expr::Annotation(annotation) => format_annotation(annotation, substitutions, source),
        Expr::Type(ty) => format_type(ty, substitutions, source),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xenomorph_common::lexer::Lexer;
    use xenomorph_common::parser::Parser;

    fn parse(source: &str) -> Vec<Declaration> {
        let tokens = Box::leak(Box::new(
            Lexer::tokenize(Box::leak(source.to_string().into_boxed_str()))
                .expect("hover fixture should lex"),
        ));
        let (ast, diagnostics) = Parser::parse(tokens, source);
        assert!(
            diagnostics.is_empty(),
            "unexpected diagnostics: {diagnostics:#?}"
        );
        ast
    }

    #[test]
    fn specialized_hover_substitutes_generics_in_one_declaration_layer() {
        let source = "type Ty<T> = { field1: T, field2: Ty2[], nested: Dict<string, T> } @ann1 @ann2(P1, P2, \"asd\");";
        let ast = parse(source);

        assert_eq!(
            format_type_declaration(&ast[0], &["string".to_string()], source, None).as_deref(),
            Some(
                "type Ty<string> = {\n  field1: string,\n  field2: Ty2[],\n  nested: Dict<string, string>,\n} @ann1 @ann2(P1, P2, \"asd\");"
            )
        );
    }

    #[test]
    fn unspecialized_hover_preserves_generic_constraints() {
        let source = "type Ty<T: HasLength> = T @minlen(1);";
        let ast = parse(source);

        assert_eq!(
            format_type_declaration(&ast[0], &[], source, None).as_deref(),
            Some("type Ty<T: HasLength> = T @minlen(1);")
        );
    }

    #[test]
    fn hover_finds_arguments_on_the_exact_nested_reference() {
        let source = "type Use = Dict<Ty<string>, Ty<u8>>;";
        let ast = parse(source);
        let Declaration::Type { ty, .. } = &ast[0] else {
            panic!("expected a type declaration");
        };
        let Type::Simple(SimpleType::Identifier(_, Some(arguments))) = &ty.0 else {
            panic!("expected a specialized type");
        };
        let SimpleType::Identifier(second_ty, _) = &arguments[1] else {
            panic!("expected a nested type reference");
        };

        assert_eq!(
            type_arguments_at_token(&ast, second_ty, source),
            Some(vec!["u8".to_string()])
        );
    }
}
