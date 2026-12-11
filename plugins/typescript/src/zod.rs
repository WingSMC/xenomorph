//! Zod schema generation for declarations tagged with `@TS::zod()`.

use std::cmp::Ordering;
use std::collections::{
    BTreeMap,
    HashMap,
    HashSet,
};

use xenomorph_common::parser::{
    Declaration,
    Expr,
};
use xenomorph_common::semantic::{
    OwnedField,
    OwnedLiteral,
    OwnedType,
    TypeDefinition,
    TypeHierarchy,
};
use xenomorph_common::{
    XenoDiagSeverity,
    XenoDiagnostic,
};

use super::{
    ts_import_specifier,
    typescript_property_name,
    typescript_string_literal,
    value_uses_bigint,
    DEFAULT_ENUM_DISCRIMINANT,
    DEFAULT_ENUM_VALUE,
};

pub(crate) const ANNOTATION: &str = "TS::zod";
const SUFFIX: &str = "ZodSchema";
const UTILITIES: &[&str] = &["Pick", "Omit", "Partial", "Complete", "Keyof", "Required"];

/// Generated Zod code for one module.
pub(crate) struct ZodSchemas {
    /// `import` lines, starting with the `zod` default import.
    pub imports: String,
    pub body: String,
    /// TypeScript type names referenced by recursive schema annotations.
    pub type_names: HashSet<String>,
}

/// Module path and declaration name of a source declaration.
type Key = (String, String);

/// Base schema and `(method, value)` bounds of a sized builtin.
type BuiltinParts = (&'static str, &'static [(&'static str, &'static str)]);

pub(crate) fn generate(
    ast: &[Declaration],
    source: &str,
    module_path: &str,
    hierarchy: &TypeHierarchy,
    imported_types: &HashMap<String, Vec<String>>,
    errors: &mut Vec<XenoDiagnostic>,
) -> Option<ZodSchemas> {
    let mut roots = Vec::new();
    let mut patterns = HashMap::new();
    for declaration in ast {
        let Declaration::Type { name, ty, .. } = declaration else {
            continue;
        };
        for annotation in &ty.1 {
            match annotation.ident.text(source) {
                ANNOTATION => roots.push((name.text(source).to_string(), annotation.ident)),
                "match" => {
                    if let Some(Expr::Regex(pattern)) = annotation.params.first() {
                        patterns.insert(
                            name.text(source).to_string(),
                            pattern.text(source).to_string(),
                        );
                    }
                }
                _ => {}
            }
        }
    }
    if roots.is_empty() {
        return None;
    }

    let mut generator = ZodGenerator {
        hierarchy,
        module_path,
        imported_types,
        patterns,
        names: HashMap::new(),
        taken: HashSet::new(),
        emitted: HashSet::new(),
        stack: Vec::new(),
        recursive: HashSet::new(),
        imports: BTreeMap::new(),
        type_names: HashSet::new(),
        body: String::new(),
        problems: Vec::new(),
    };
    for (name, _) in &roots {
        let schema = format!("{name}{SUFFIX}");
        generator.taken.insert(schema.clone());
        generator
            .names
            .insert((module_path.to_string(), name.clone()), schema);
    }
    for (name, location) in roots {
        let key = (module_path.to_string(), name);
        if !generator.emitted.contains(&key) {
            generator.emit(&key);
        }
        errors.extend(
            generator
                .problems
                .drain(..)
                .map(|(severity, message)| XenoDiagnostic {
                    tags: vec![],
                    location,
                    message: format!("Zod schema for '{}': {message}", key.1),
                    severity,
                }),
        );
    }

    let mut imports = String::from("import z from \"zod\";\n");
    for (path, names) in &generator.imports {
        let names: Vec<_> = names
            .iter()
            .map(|(name, alias)| match name == alias {
                true => name.clone(),
                false => format!("{name} as {alias}"),
            })
            .collect();
        imports.push_str(&format!(
            "import {{ {} }} from \"{}\";\n",
            names.join(", "),
            ts_import_specifier(module_path, path)
        ));
    }
    Some(ZodSchemas {
        imports,
        body: generator.body,
        type_names: generator.type_names,
    })
}

fn is_tagged(definition: &TypeDefinition) -> bool {
    definition
        .annotations
        .iter()
        .any(|annotation| annotation.name == ANNOTATION)
}

struct ZodGenerator<'a> {
    hierarchy: &'a TypeHierarchy,
    module_path: &'a str,
    imported_types: &'a HashMap<String, Vec<String>>,
    /// Regex literals of local `@match` annotations; the hierarchy drops them.
    patterns: HashMap<String, String>,
    names: HashMap<Key, String>,
    taken: HashSet<String>,
    emitted: HashSet<Key>,
    stack: Vec<Key>,
    recursive: HashSet<Key>,
    /// Schemas of declarations tagged in other modules: `(exported, local alias)`.
    imports: BTreeMap<String, Vec<(String, String)>>,
    type_names: HashSet<String>,
    body: String,
    problems: Vec<(XenoDiagSeverity, String)>,
}

impl ZodGenerator<'_> {
    fn problem(&mut self, message: String) -> String {
        self.problems.push((XenoDiagSeverity::Err, message));
        "z.unknown()".to_string()
    }

    fn schema_name(&mut self, key: &Key) -> String {
        if let Some(name) = self.names.get(key) {
            return name.clone();
        }
        let mut name = format!("{}{SUFFIX}", key.1);
        let mut index = 2;
        while !self.taken.insert(name.clone()) {
            name = format!("{}{index}{SUFFIX}", key.1);
            index += 1;
        }
        let tagged_elsewhere = key.0 != self.module_path
            && self
                .hierarchy
                .get_type_in(Some(&key.0), &key.1)
                .is_some_and(is_tagged);
        if tagged_elsewhere {
            self.imports
                .entry(key.0.clone())
                .or_default()
                .push((format!("{}{SUFFIX}", key.1), name.clone()));
            self.emitted.insert(key.clone());
        }
        self.names.insert(key.clone(), name.clone());
        name
    }

    fn reference(&mut self, module_path: &str, name: &str, arguments: Vec<String>) -> String {
        let key = (module_path.to_string(), name.to_string());
        let schema = self.schema_name(&key);
        let call = match arguments.is_empty() {
            true => schema,
            false => format!("{schema}({})", arguments.join(", ")),
        };
        if self.stack.contains(&key) {
            self.recursive.insert(key);
            return format!("z.lazy(() => {call})");
        }
        if !self.emitted.contains(&key) {
            self.emit(&key);
        }
        call
    }

    /// Writes the schema of a declaration after the schemas it depends on.
    fn emit(&mut self, key: &Key) {
        let hierarchy = self.hierarchy;
        let Some(definition) = hierarchy.get_type_in(Some(&key.0), &key.1) else {
            self.problem(format!("unknown type '{}'", key.1));
            return;
        };
        let name = self.schema_name(key);
        self.stack.push(key.clone());
        let params: Vec<String> = definition
            .generic_params
            .iter()
            .map(|parameter| parameter.name.clone())
            .collect();
        let expression = self.declaration_schema(definition, &params);
        self.stack.pop();
        self.emitted.insert(key.clone());

        let export = match key.0 == self.module_path && is_tagged(definition) {
            true => "export ",
            false => "",
        };
        let recursive = self.recursive.contains(key);
        if params.is_empty() {
            let annotation = match recursive {
                true => format!(": {}", self.recursive_annotation(key)),
                false => String::new(),
            };
            self.body.push_str(&format!(
                "{export}const {name}{annotation} = {expression};\n"
            ));
        } else {
            let bounds: Vec<_> = params
                .iter()
                .map(|parameter| format!("{parameter} extends z.ZodTypeAny"))
                .collect();
            let params: Vec<_> = params
                .iter()
                .map(|parameter| format!("{parameter}: {parameter}"))
                .collect();
            let returns = if recursive { ": z.ZodTypeAny" } else { "" };
            self.body.push_str(&format!(
                "{export}const {name} = <{}>({}){returns} => {expression};\n",
                bounds.join(", "),
                params.join(", ")
            ));
        }
    }

    /// A recursive schema needs an explicit type to break TypeScript's inference cycle.
    fn recursive_annotation(&mut self, key: &Key) -> String {
        let visible = key.0 == self.module_path
            || self
                .imported_types
                .get(&key.0)
                .is_some_and(|names| names.contains(&key.1));
        if !visible {
            return "z.ZodTypeAny".to_string();
        }
        self.type_names.insert(key.1.clone());
        format!("z.ZodType<{}>", key.1)
    }

    fn declaration_schema(&mut self, definition: &TypeDefinition, params: &[String]) -> String {
        let context = definition.module_path.as_deref().unwrap_or_default();
        if let Some(override_type) = definition.use_type("TS") {
            return match override_type {
                OwnedType::Literal(OwnedLiteral::String(code)) if context == self.module_path => {
                    format!("z.custom<{code}>()")
                }
                OwnedType::Literal(OwnedLiteral::String(_)) => "z.any()".to_string(),
                other => self.schema(other, context, params),
            };
        }
        let Some(body) = &definition.body else {
            return self.problem(format!("'{}' has no declaration body", definition.name));
        };
        let (inner, optional) = match body {
            OwnedType::Optional(inner) => (inner.as_ref(), true),
            body => (body, false),
        };
        let mut checks = Checks::default();
        let mut expression = match (inner, self.builtin_checks(inner, context, params)) {
            (_, Some((base, builtin))) => {
                for (method, value) in builtin {
                    checks.add(method, value.to_string());
                }
                base.to_string()
            }
            (OwnedType::Enum(variants), None) => {
                self.enum_schema(variants, definition, context, params)
            }
            (inner, None) => self.schema(inner, context, params),
        };
        self.refinements(definition, inner, context, &mut checks);
        let bigint = self.is_bigint(inner, context, 0);
        expression.push_str(&checks.render(bigint));
        if optional {
            expression.push_str(".optional()");
        }
        expression.push_str(&self.default(definition, bigint));
        expression
    }

    /// The base schema and bounds of a sized builtin, so annotations can tighten the bounds.
    fn builtin_checks(
        &self,
        ty: &OwnedType,
        context: &str,
        params: &[String],
    ) -> Option<BuiltinParts> {
        let definition = match ty {
            OwnedType::Named { name, arguments }
                if arguments.is_empty() && !params.contains(name) =>
            {
                self.hierarchy.get_type_from(Some(context), name)
            }
            OwnedType::Qualified {
                module_path,
                name,
                arguments,
            } if arguments.is_empty() => self.hierarchy.get_type_in(module_path.as_deref(), name),
            _ => None,
        }?;
        match definition.module_path {
            None => builtin_parts(&definition.name),
            Some(_) => None,
        }
    }

    /// `.default(value)` for the first `@default` or `@defaultIfMissing` annotation.
    fn default(&mut self, definition: &TypeDefinition, bigint: bool) -> String {
        let Some(annotation) = definition
            .annotations
            .iter()
            .find(|annotation| matches!(annotation.name.as_str(), "default" | "defaultIfMissing"))
        else {
            return String::new();
        };
        let Some(argument) = annotation.arguments.first() else {
            return String::new();
        };
        if matches!(argument, OwnedType::Named { name, arguments } if name == "null" && arguments.is_empty())
        {
            // A missing value already parses as `undefined`, which is how TypeScript models `?T`.
            return String::new();
        }
        match (js_value(argument, bigint), argument) {
            (Some(value), OwnedType::Struct(_)) => format!(".default(() => ({value}))"),
            (Some(value), OwnedType::Tuple(_)) => format!(".default(() => {value})"),
            (Some(value), _) => format!(".default({value})"),
            (None, _) => {
                self.problems.push((
                    XenoDiagSeverity::Warn,
                    format!(
                        "the @{} value is not supported and is ignored",
                        annotation.name
                    ),
                ));
                String::new()
            }
        }
    }

    /// Adds the validation annotations of a declaration to `checks`.
    fn refinements(
        &mut self,
        definition: &TypeDefinition,
        body: &OwnedType,
        context: &str,
        checks: &mut Checks,
    ) {
        let set = matches!(body, OwnedType::Set(set) if set.values.is_none());
        for annotation in &definition.annotations {
            let value = match annotation.arguments.first() {
                Some(OwnedType::Literal(OwnedLiteral::Integer { value, .. })) => value.to_string(),
                Some(OwnedType::Literal(OwnedLiteral::Float { value, .. })) => value.to_string(),
                _ => String::new(),
            };
            let method = match annotation.name.as_str() {
                "min" | "minlen" => "min",
                "max" | "maxlen" => "max",
                "gt" => "gt",
                "lt" => "lt",
                "multipleof" => "multipleOf",
                "len" if set => "size",
                "len" => "length",
                "match" => {
                    let pattern = (context == self.module_path)
                        .then(|| self.patterns.get(&definition.name))
                        .flatten();
                    match pattern {
                        Some(pattern) => checks.add("regex", pattern.clone()),
                        None => self.problems.push((
                            XenoDiagSeverity::Warn,
                            format!(
                                "the @match pattern of imported type '{}' is not enforced",
                                definition.name
                            ),
                        )),
                    }
                    continue;
                }
                _ => continue,
            };
            if !value.is_empty() {
                checks.add(method, value);
            }
        }
    }

    fn is_bigint(&self, ty: &OwnedType, context: &str, depth: usize) -> bool {
        let definition = match ty {
            OwnedType::Optional(inner) => return self.is_bigint(inner, context, depth),
            OwnedType::Named { name, .. } => self.hierarchy.get_type_from(Some(context), name),
            OwnedType::Qualified {
                module_path, name, ..
            } => self.hierarchy.get_type_in(module_path.as_deref(), name),
            _ => None,
        };
        let Some(definition) = definition else {
            return false;
        };
        match (&definition.module_path, &definition.body) {
            (None, _) => matches!(
                definition.name.as_str(),
                "i64" | "i128" | "u64" | "u128" | "bigint" | "integer"
            ),
            (Some(module_path), Some(body)) if depth < 32 => {
                self.is_bigint(body, module_path, depth + 1)
            }
            _ => false,
        }
    }

    fn schema(&mut self, ty: &OwnedType, context: &str, params: &[String]) -> String {
        let hierarchy = self.hierarchy;
        match ty {
            OwnedType::Named { name, arguments } => {
                if arguments.is_empty() && params.contains(name) {
                    return name.clone();
                }
                match hierarchy.get_type_from(Some(context), name) {
                    Some(definition) => self.named_schema(definition, arguments, context, params),
                    None => self.problem(format!("unknown type '{name}'")),
                }
            }
            OwnedType::Qualified {
                module_path,
                name,
                arguments,
            } => match hierarchy.get_type_in(module_path.as_deref(), name) {
                Some(definition) => self.named_schema(definition, arguments, context, params),
                None => self.problem(format!("unknown type '{name}'")),
            },
            OwnedType::Array(inner) => format!("z.array({})", self.schema(inner, context, params)),
            OwnedType::Optional(inner) => {
                format!("{}.optional()", self.schema(inner, context, params))
            }
            OwnedType::Literal(literal) => literal_schema(literal),
            OwnedType::Tuple(items) => {
                // `.optional()` would make the element itself omissible in Zod 4.
                let items: Vec<_> = items
                    .iter()
                    .map(|item| match item {
                        OwnedType::Optional(inner) => {
                            format!("{}.or(z.undefined())", self.schema(inner, context, params))
                        }
                        item => self.schema(item, context, params),
                    })
                    .collect();
                format!("z.tuple([{}])", items.join(", "))
            }
            OwnedType::Set(set) => match (&set.values, &set.element_type) {
                (Some(values), _) => union(values.iter().map(literal_schema).collect()),
                (None, Some(element)) => {
                    format!("z.set({})", self.schema(element, context, params))
                }
                (None, None) => "z.never()".to_string(),
            },
            OwnedType::Struct(fields) => self.object(fields, context, params),
            OwnedType::Enum(variants) => self.variants_schema(
                variants,
                (DEFAULT_ENUM_DISCRIMINANT, DEFAULT_ENUM_VALUE),
                context,
                params,
            ),
            OwnedType::Sum(items) => {
                let mut optional = false;
                let mut members = Vec::new();
                for item in items {
                    let item = match item {
                        OwnedType::Optional(inner) => {
                            optional = true;
                            inner.as_ref()
                        }
                        item => item,
                    };
                    members.push(self.schema(item, context, params));
                }
                let schema = union(members);
                match optional {
                    true => format!("{schema}.optional()"),
                    false => schema,
                }
            }
            OwnedType::Intersection(items) => items
                .iter()
                .map(|item| self.schema(item, context, params))
                .reduce(|left, right| format!("z.intersection({left}, {right})"))
                .unwrap_or_else(|| "z.unknown()".to_string()),
            OwnedType::Generic { name, .. } => name.clone(),
        }
    }

    fn named_schema(
        &mut self,
        definition: &TypeDefinition,
        arguments: &[OwnedType],
        context: &str,
        params: &[String],
    ) -> String {
        let Some(module_path) = &definition.module_path else {
            return self.builtin_schema(&definition.name, arguments, context, params);
        };
        let arguments = arguments
            .iter()
            .map(|argument| self.schema(argument, context, params))
            .collect();
        self.reference(module_path, &definition.name, arguments)
    }

    fn builtin_schema(
        &mut self,
        name: &str,
        arguments: &[OwnedType],
        context: &str,
        params: &[String],
    ) -> String {
        if UTILITIES.contains(&name) {
            let utility = OwnedType::Named {
                name: name.to_string(),
                arguments: arguments.to_vec(),
            };
            let mut hierarchy = self.hierarchy.clone();
            hierarchy.set_current_module(context);
            return match hierarchy.evaluate_type(&utility) {
                Ok(OwnedType::Named {
                    name: evaluated, ..
                }) if UTILITIES.contains(&evaluated.as_str()) => {
                    self.problem(format!("cannot evaluate type utility '{name}'"))
                }
                Ok(evaluated) => self.schema(&evaluated, context, params),
                Err(error) => self.problem(error.to_string()),
            };
        }
        if let ("Dict", [key, value]) = (name, arguments) {
            return format!(
                "z.record({}, {})",
                self.schema(key, context, params),
                self.schema(value, context, params)
            );
        }
        if let Some((base, checks)) = builtin_parts(name) {
            let bigint = base == "z.bigint()";
            let mut schema = base.to_string();
            for (method, value) in checks {
                let suffix = if bigint { "n" } else { "" };
                schema.push_str(&format!(".{method}({value}{suffix})"));
            }
            return schema;
        }
        let schema = match name {
            "string" | "date" | "datetime" | "duration" | "hostname" | "ip" | "ipv4" | "ipv6"
            | "semver" | "strong_password" | "xml" | "yaml" | "json" | "toml" | "csv" | "tsv" => {
                "z.string()"
            }
            "uuid" => "z.string().uuid()",
            "email" => "z.string().email()",
            "url" => "z.string().url()",
            "bool" => "z.boolean()",
            "number" | "f32" | "f64" | "decimal" => "z.number()",
            "bigint" | "integer" => "z.bigint()",
            "binary" => "z.instanceof(Uint8Array)",
            "file" => "z.instanceof(File)",
            "regex" => "z.instanceof(RegExp)",
            "symbol" | "TS::symbol" => "z.symbol()",
            "NEVER" => "z.never()",
            "any" => "z.any()",
            "null" => "z.null()",
            _ => return self.problem(format!("type '{name}' has no Zod mapping")),
        };
        schema.to_string()
    }

    fn object(&mut self, fields: &[OwnedField], context: &str, params: &[String]) -> String {
        if fields.is_empty() {
            return "z.object({})".to_string();
        }
        let fields: Vec<_> = fields
            .iter()
            .map(|field| {
                format!(
                    "{}: {}",
                    typescript_property_name(&field.name),
                    self.schema(&field.ty, context, params)
                )
            })
            .collect();
        format!("z.object({{ {} }})", fields.join(", "))
    }

    fn enum_schema(
        &mut self,
        variants: &[OwnedField],
        definition: &TypeDefinition,
        context: &str,
        params: &[String],
    ) -> String {
        let field = |local: &str, default| {
            let name = format!("TS::{local}");
            definition
                .annotations
                .iter()
                .find(|annotation| annotation.name == name)
                .and_then(|annotation| match annotation.arguments.first() {
                    Some(OwnedType::Literal(OwnedLiteral::String(value))) => Some(value.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| String::from(default))
        };
        let names = (
            field("enum_discriminant", DEFAULT_ENUM_DISCRIMINANT),
            field("enum_value", DEFAULT_ENUM_VALUE),
        );
        self.variants_schema(
            variants,
            (names.0.as_str(), names.1.as_str()),
            context,
            params,
        )
    }

    fn variants_schema(
        &mut self,
        variants: &[OwnedField],
        (discriminant, payload): (&str, &str),
        context: &str,
        params: &[String],
    ) -> String {
        let numeric = variants.iter().all(|variant| match &variant.ty {
            OwnedType::Literal(OwnedLiteral::Float { .. }) => true,
            OwnedType::Literal(OwnedLiteral::Integer { value, cast, .. }) => {
                !value_uses_bigint(value, cast.as_deref())
            }
            _ => false,
        });
        if numeric {
            return union(
                variants
                    .iter()
                    .map(|variant| self.schema(&variant.ty, context, params))
                    .collect(),
            );
        }
        let discriminant = typescript_property_name(discriminant);
        let payload = typescript_property_name(payload);
        let members = variants
            .iter()
            .map(|variant| {
                format!(
                    "z.object({{ {discriminant}: z.literal({}), {payload}: {} }})",
                    typescript_string_literal(&variant.name),
                    self.schema(&variant.ty, context, params)
                )
            })
            .collect();
        union(members)
    }
}

/// Zod method calls that merge repeated methods, keeping the strictest bound.
#[derive(Default)]
struct Checks(Vec<(&'static str, String)>);

impl Checks {
    fn add(&mut self, method: &'static str, value: String) {
        let replace = |current: &String| match method {
            "min" | "gt" => compare(&value, current) == Ordering::Greater,
            "max" | "lt" => compare(&value, current) == Ordering::Less,
            _ => true,
        };
        let existing = match method {
            "regex" => self.0.iter_mut().find(|(m, v)| *m == method && *v == value),
            _ => self.0.iter_mut().find(|(m, _)| *m == method),
        };
        match existing {
            Some((_, current)) => {
                if replace(current) {
                    *current = value;
                }
            }
            None => self.0.push((method, value)),
        }
    }

    fn render(&self, bigint: bool) -> String {
        self.0
            .iter()
            .map(|(method, value)| {
                let numeric = matches!(*method, "min" | "max" | "gt" | "lt" | "multipleOf");
                let suffix = if bigint && numeric && !value.contains('.') {
                    "n"
                } else {
                    ""
                };
                format!(".{method}({value}{suffix})")
            })
            .collect()
    }
}

fn compare(left: &str, right: &str) -> Ordering {
    if let (Ok(left), Ok(right)) = (left.parse::<i128>(), right.parse::<i128>()) {
        return left.cmp(&right);
    }
    if let (Ok(left), Ok(right)) = (left.parse::<u128>(), right.parse::<u128>()) {
        return left.cmp(&right);
    }
    match (left.parse::<f64>(), right.parse::<f64>()) {
        (Ok(left), Ok(right)) => left.partial_cmp(&right).unwrap_or(Ordering::Equal),
        _ => Ordering::Equal,
    }
}

/// Base schema and bounds of sized builtins; bigint bounds omit the `n` suffix.
fn builtin_parts(name: &str) -> Option<BuiltinParts> {
    const INT: &str = "z.number().int()";
    const BIG: &str = "z.bigint()";
    Some(match name {
        "char" => ("z.string()", &[("length", "1")]),
        "i4" => (INT, &[("min", "-8"), ("max", "7")]),
        "i8" => (INT, &[("min", "-128"), ("max", "127")]),
        "i16" => (INT, &[("min", "-32768"), ("max", "32767")]),
        "i32" => (INT, &[("min", "-2147483648"), ("max", "2147483647")]),
        "u4" => (INT, &[("min", "0"), ("max", "15")]),
        "u8" => (INT, &[("min", "0"), ("max", "255")]),
        "u16" => (INT, &[("min", "0"), ("max", "65535")]),
        "u32" => (INT, &[("min", "0"), ("max", "4294967295")]),
        "i64" => (
            BIG,
            &[
                ("min", "-9223372036854775808"),
                ("max", "9223372036854775807"),
            ],
        ),
        "u64" => (BIG, &[("min", "0"), ("max", "18446744073709551615")]),
        "i128" => (
            BIG,
            &[
                ("min", "-170141183460469231731687303715884105728"),
                ("max", "170141183460469231731687303715884105727"),
            ],
        ),
        "u128" => (
            BIG,
            &[
                ("min", "0"),
                ("max", "340282366920938463463374607431768211455"),
            ],
        ),
        _ => return None,
    })
}

/// The JavaScript expression of a `@default` value: a literal, or a list or struct of those.
fn js_value(value: &OwnedType, bigint: bool) -> Option<String> {
    Some(match value {
        OwnedType::Literal(OwnedLiteral::String(value)) => typescript_string_literal(value),
        OwnedType::Literal(OwnedLiteral::Integer { value, cast, .. })
            if bigint || value_uses_bigint(value, cast.as_deref()) =>
        {
            format!("{value}n")
        }
        OwnedType::Literal(OwnedLiteral::Integer { value, .. }) => value.to_string(),
        OwnedType::Literal(OwnedLiteral::Float { value, .. }) => value.to_string(),
        OwnedType::Literal(OwnedLiteral::Boolean(value)) => value.to_string(),
        OwnedType::Named { name, arguments } if name == "null" && arguments.is_empty() => {
            "null".to_string()
        }
        OwnedType::Tuple(items) => {
            let items = items
                .iter()
                .map(|item| js_value(item, false))
                .collect::<Option<Vec<_>>>()?;
            format!("[{}]", items.join(", "))
        }
        OwnedType::Struct(fields) if fields.is_empty() => "{}".to_string(),
        OwnedType::Struct(fields) => {
            let fields = fields
                .iter()
                .map(|field| {
                    let value = js_value(&field.ty, false)?;
                    Some(format!(
                        "{}: {value}",
                        typescript_property_name(&field.name)
                    ))
                })
                .collect::<Option<Vec<_>>>()?;
            format!("{{ {} }}", fields.join(", "))
        }
        _ => return None,
    })
}

fn literal_schema(literal: &OwnedLiteral) -> String {
    let value = match literal {
        OwnedLiteral::Integer { value, cast, .. } if value_uses_bigint(value, cast.as_deref()) => {
            format!("{value}n")
        }
        OwnedLiteral::Integer { value, .. } => value.to_string(),
        OwnedLiteral::Float { value, .. } => value.to_string(),
        OwnedLiteral::String(value) => typescript_string_literal(value),
        OwnedLiteral::Boolean(value) => value.to_string(),
    };
    format!("z.literal({value})")
}

/// Distinct source types can map to the same schema (e.g. `f32` and `f64`).
fn union(members: Vec<String>) -> String {
    let mut unique: Vec<String> = Vec::new();
    for member in members {
        if !unique.contains(&member) {
            unique.push(member);
        }
    }
    match unique.len() {
        0 => "z.never()".to_string(),
        1 => unique.pop().expect("one member"),
        _ => format!("z.union([{}])", unique.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use xenomorph_common::lexer::Lexer;
    use xenomorph_common::parser::Parser;
    use xenomorph_common::semantic::{
        declaration_annotations,
        AnalyzerListener,
        TypeDeclarationInfo,
        BUILTIN_TYPES,
    };

    use super::*;
    use crate::TsGenerator;

    /// Imported names per module path.
    type Imports<'a> = &'a [(&'a str, &'a [&'a str])];

    /// Generates `target` from `(module path, source, imported modules)` entries.
    fn generate_module(
        modules: &[(&str, &str, Imports)],
        target: &str,
    ) -> (String, Vec<XenoDiagnostic>) {
        let mut hierarchy = TypeHierarchy::default();
        for builtin in BUILTIN_TYPES {
            hierarchy.insert_semantic_type(builtin);
        }
        let mut target_ast = None;
        for (path, source, imports) in modules {
            let bindings: HashMap<String, Vec<String>> = imports
                .iter()
                .map(|(module, names)| {
                    let names = names.iter().map(|name| name.to_string()).collect();
                    (module.to_string(), names)
                })
                .collect();
            hierarchy.register_module(*path, bindings.keys().cloned().collect());
            hierarchy.register_bindings(path.to_string(), bindings);
            let tokens = Lexer::tokenize(source).unwrap();
            let (ast, diagnostics) = Parser::parse(&tokens, source);
            assert!(diagnostics.is_empty(), "{diagnostics:#?}");
            for declaration in &ast {
                if let Declaration::Type {
                    name, generics, ty, ..
                } = declaration
                {
                    let name = name.text(source);
                    let info = TypeDeclarationInfo::from_ast(generics.as_deref(), &ty.0, source);
                    hierarchy.insert_declaration(*path, name, info);
                    let annotations = declaration_annotations(&ty.1, source);
                    hierarchy.set_declaration_annotations(path, name, annotations);
                }
            }
            if *path == target {
                target_ast = Some((source, imports));
            }
        }
        let (source, imports) = target_ast.expect("target module");
        hierarchy.set_current_module(target);
        let mut generator = TsGenerator::new();
        generator.set_source(source);
        generator.module_path = target.to_string();
        generator.imported_types = imports
            .iter()
            .map(|(module, names)| {
                let names = names.iter().map(|name| name.to_string()).collect();
                (module.to_string(), names)
            })
            .collect();
        generator.type_hierarchy = hierarchy;
        let tokens = Lexer::tokenize(source).unwrap();
        let (ast, _) = Parser::parse(&tokens, source);
        let mut errors = Vec::new();
        generator.on_before_ast(&ast, &mut errors);
        (generator.out, errors)
    }

    #[test]
    fn tagged_types_export_a_schema_built_from_private_sub_schemas() {
        let source = concat!(
            "type Name = string @minlen(1) @maxlen(20) @match(/^[a-z]+$/); ",
            "type Age = u8 @min(13); ",
            "type Role = set [\"admin\", \"user\"]; ",
            "type Shape = enum { Circle: f64, Square: Name } @TS::enum_discriminant(\"type\"); ",
            "type Level = enum { Low: 1, High: 2 }; ",
            "type Box<T> = { value: T }; ",
            "type Pair = [string, ?i32]; ",
            "pub type User = { name: Name, age: ?Age, roles: Role[], shape: Shape, ",
            "level: Level, tags: Dict<string, u64>, boxed: Box<bool>, pair: Pair } ",
            "@TS::zod(); ",
            "type Unused = string;",
        );
        let (output, errors) = generate_module(&[("index", source, &[])], "index");
        assert!(errors.is_empty(), "{errors:#?}");

        assert!(output.contains("import z from \"zod\";\n"), "{output}");
        let schemas = output.split_once("};\n\n").map_or("", |(_, rest)| rest);
        for expected in [
            "const NameZodSchema = z.string().min(1).max(20).regex(/^[a-z]+$/);\n",
            "const AgeZodSchema = z.number().int().min(13).max(255);\n",
            "const RoleZodSchema = z.union([z.literal(\"admin\"), z.literal(\"user\")]);\n",
            concat!(
                "const ShapeZodSchema = z.union([",
                "z.object({ type: z.literal(\"Circle\"), value: z.number() }), ",
                "z.object({ type: z.literal(\"Square\"), value: NameZodSchema })]);\n"
            ),
            "const LevelZodSchema = z.union([z.literal(1), z.literal(2)]);\n",
            "const BoxZodSchema = <T extends z.ZodTypeAny>(T: T) => z.object({ value: T });\n",
            concat!(
                "export const UserZodSchema = z.object({ name: NameZodSchema, ",
                "age: AgeZodSchema.optional(), roles: z.array(RoleZodSchema), ",
                "shape: ShapeZodSchema, level: LevelZodSchema, ",
                "tags: z.record(z.string(), z.bigint().min(0n).max(18446744073709551615n)), ",
                "boxed: BoxZodSchema(z.boolean()), pair: PairZodSchema });\n"
            ),
            concat!(
                "const PairZodSchema = z.tuple([z.string(), ",
                "z.number().int().min(-2147483648).max(2147483647).or(z.undefined())]);\n"
            ),
        ] {
            assert!(schemas.contains(expected), "missing {expected}\n{output}");
        }
        assert!(
            schemas.find("const NameZodSchema") < schemas.find("const ShapeZodSchema"),
            "{output}"
        );
        assert!(!output.contains("UnusedZodSchema"), "{output}");
        assert_eq!(output.matches("export const").count(), 1, "{output}");
    }

    #[test]
    fn defaults_and_merged_bounds() {
        let source = concat!(
            "type Port = u16 @default(8080); ",
            "type Flag = ?bool @defaultIfMissing(true); ",
            "type Maybe = ?string @defaultIfMissing(null); ",
            "type Tags = ?string[] @defaultIfMissing([\"a\"]); ",
            "type Options = { debug: ?bool } @defaultIfMissing({ debug: true }); ",
            "type Big = u64 @min(1) @max(10) @max(20) @default(5); ",
            "type Config = { port: Port, flag: Flag, maybe: Maybe, tags: Tags, ",
            "options: Options, big: Big } @TS::zod();",
        );
        let (output, errors) = generate_module(&[("index", source, &[])], "index");
        assert!(errors.is_empty(), "{errors:#?}");
        for expected in [
            "const PortZodSchema = z.number().int().min(0).max(65535).default(8080);\n",
            "const FlagZodSchema = z.boolean().optional().default(true);\n",
            "const MaybeZodSchema = z.string().optional();\n",
            "const TagsZodSchema = z.array(z.string()).optional().default(() => [\"a\"]);\n",
            concat!(
                "const OptionsZodSchema = z.object({ debug: z.boolean().optional() })",
                ".default(() => ({ debug: true }));\n"
            ),
            "const BigZodSchema = z.bigint().min(1n).max(10n).default(5n);\n",
        ] {
            assert!(output.contains(expected), "missing {expected}\n{output}");
        }
    }

    #[test]
    fn tagged_sub_types_are_exported_and_reused() {
        let source = concat!(
            "type Address = { city: string } @TS::zod(); ",
            "type User = { home: Address, work: ?Address } @TS::zod();",
        );
        let (output, errors) = generate_module(&[("index", source, &[])], "index");
        assert!(errors.is_empty(), "{errors:#?}");
        assert!(output.contains(concat!(
            "export const AddressZodSchema = z.object({ city: z.string() });\n",
            "export const UserZodSchema = z.object({ home: AddressZodSchema, ",
            "work: AddressZodSchema.optional() });\n"
        )));
    }

    #[test]
    fn recursive_types_use_lazy_schemas_with_an_explicit_type() {
        let source = "type Tree = { children: Tree[], parent: ?Node } @TS::zod(); type Node = { tree: Tree };";
        let (output, errors) = generate_module(&[("index", source, &[])], "index");
        assert!(errors.is_empty(), "{errors:#?}");
        assert!(
            output.contains(
                "const NodeZodSchema = z.object({ tree: z.lazy(() => TreeZodSchema) });\n"
            ),
            "{output}"
        );
        assert!(
            output.contains(concat!(
                "export const TreeZodSchema: z.ZodType<Tree> = z.object({ ",
                "children: z.array(z.lazy(() => TreeZodSchema)), ",
                "parent: NodeZodSchema.optional() });\n"
            )),
            "{output}"
        );
    }

    #[test]
    fn imported_schemas_are_imported_when_tagged_and_generated_otherwise() {
        let shared = concat!(
            "pub type Id = string @TS::zod(); ",
            "pub type Point = { x: f64 }; ",
            "pub type Code = string @match(/^[A-Z]+$/);",
        );
        let index = "pub type Item = { id: Id, at: Point, code: Code } @TS::zod();";
        let imports: &[(&str, &[&str])] = &[("shared", &["Id", "Point", "Code"])];
        let (output, errors) = generate_module(
            &[("shared", shared, &[]), ("index", index, imports)],
            "index",
        );
        assert!(
            output.contains("import z from \"zod\";\nimport { IdZodSchema } from \"./shared\";\n"),
            "{output}"
        );
        assert!(!output.contains("const IdZodSchema"), "{output}");
        assert!(
            output.contains("const PointZodSchema = z.object({ x: z.number() });\n"),
            "{output}"
        );
        assert!(
            output.contains("const CodeZodSchema = z.string();\n"),
            "{output}"
        );
        assert_eq!(errors.len(), 1, "{errors:#?}");
        assert_eq!(errors[0].severity, XenoDiagSeverity::Warn);
        assert!(errors[0].message.contains("@match"), "{errors:#?}");
    }

    #[test]
    fn modules_without_tags_do_not_import_zod() {
        let (output, errors) = generate_module(&[("index", "type A = string;", &[])], "index");
        assert!(errors.is_empty(), "{errors:#?}");
        assert!(!output.contains("zod"), "{output}");
    }
}
