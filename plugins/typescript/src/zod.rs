//! Zod schema generation for declarations tagged with `@TS::zod()`.

use std::cmp::Ordering;
use std::collections::{
    BTreeMap,
    HashMap,
    HashSet,
};

use xenomorph_common::parser::Declaration;
use xenomorph_common::semantic::{
    annotation_names as ann,
    is_type_utility,
    type_names as ty,
    AnnotationArgument,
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
    local,
    qualified,
    ts_import_specifier,
    typescript_property_name,
    typescript_string_literal,
    value_uses_bigint,
    AS_VALUE_ANNOTATION,
    DEFAULT_ENUM_DISCRIMINANT,
    DEFAULT_ENUM_VALUE,
    NAMESPACE,
};

pub(crate) const ANNOTATION: &str = qualified::ZOD;
const SUFFIX: &str = "ZodSchema";

/// Generated Zod code for one module.
pub(crate) struct ZodSchemas {
    /// `import` lines, starting with the `zod` default import.
    pub imports: String,
    pub body: String,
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
    form_type: &str,
    errors: &mut Vec<XenoDiagnostic>,
) -> Option<ZodSchemas> {
    let mut roots = Vec::new();
    let mut public = HashSet::new();
    for declaration in ast {
        let Declaration::Type {
            public: visibility,
            name,
            ty,
            ..
        } = declaration
        else {
            continue;
        };
        if visibility.is_some() {
            public.insert(name.text(source).to_string());
        }
        if let Some(annotation) =
            ty.1.iter()
                .find(|annotation| annotation.ident.text(source) == ANNOTATION)
        {
            roots.push((name.text(source).to_string(), annotation.ident));
        }
    }
    if roots.is_empty() {
        return None;
    }

    let mut generator = ZodGenerator {
        form_type,
        hierarchy,
        module_path,
        public,
        names: HashMap::new(),
        taken: HashSet::new(),
        emitted: HashSet::new(),
        stack: Vec::new(),
        recursive: HashSet::new(),
        imports: BTreeMap::new(),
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
    })
}

fn is_tagged(definition: &TypeDefinition) -> bool {
    definition
        .annotations
        .iter()
        .any(|annotation| annotation.name == ANNOTATION)
}

/// The source declaration a named type refers to.
fn declaration<'h>(
    hierarchy: &'h TypeHierarchy,
    ty: &OwnedType,
    context: &str,
    params: &[String],
) -> Option<&'h TypeDefinition> {
    let definition = match ty {
        OwnedType::Named { name, .. } if !params.contains(name) => {
            hierarchy.get_type_from(Some(context), name)
        }
        OwnedType::Qualified {
            module_path, name, ..
        } => hierarchy.get_type_in(module_path.as_deref(), name),
        _ => None,
    }?;
    definition.module_path.as_ref().map(|_| definition)
}

struct ZodGenerator<'a> {
    form_type: &'a str,
    hierarchy: &'a TypeHierarchy,
    module_path: &'a str,
    /// Names of `pub` local declarations.
    public: HashSet<String>,
    names: HashMap<Key, String>,
    taken: HashSet<String>,
    emitted: HashSet<Key>,
    stack: Vec<Key>,
    recursive: HashSet<Key>,
    /// Schemas imported from the modules that declare them: `(exported, local alias)`.
    imports: BTreeMap<String, Vec<(String, String)>>,
    body: String,
    problems: Vec<(XenoDiagSeverity, String)>,
}

impl ZodGenerator<'_> {
    fn problem(&mut self, message: String) -> String {
        if !self
            .problems
            .iter()
            .any(|(_, existing)| *existing == message)
        {
            self.problems.push((XenoDiagSeverity::Err, message));
        }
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
        if key.0 != self.module_path {
            self.imports
                .entry(key.0.clone())
                .or_default()
                .push((format!("{}{SUFFIX}", key.1), name.clone()));
        }
        self.names.insert(key.clone(), name.clone());
        name
    }

    fn untagged(&mut self, definition: &TypeDefinition) -> String {
        let module_path = definition.module_path.as_deref().unwrap_or_default();
        let location = match module_path == self.module_path {
            true => String::new(),
            false => format!(" (module '{module_path}')"),
        };
        self.problem(format!(
            "dependency '{}'{location} is not tagged with @{ANNOTATION}()",
            definition.name
        ))
    }

    fn reference(&mut self, definition: &TypeDefinition, arguments: Vec<String>) -> String {
        let module_path = definition.module_path.as_deref().unwrap_or_default();
        if !is_tagged(definition) {
            return self.untagged(definition);
        }
        let key = (module_path.to_string(), definition.name.clone());
        let schema = self.schema_name(&key);
        let call = match arguments.is_empty() {
            true => schema,
            false => format!("{schema}({})", arguments.join(", ")),
        };
        if self.stack.contains(&key) {
            self.recursive.insert(key);
            return format!("z.lazy(() => {call})");
        }
        if key.0 == self.module_path && !self.emitted.contains(&key) {
            self.emit(&key);
        }
        call
    }

    /// Writes the schema of a local declaration after the local schemas it depends on.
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

        let export = match self.public.contains(&key.1) {
            true => "export ",
            false => "",
        };
        let recursive = self.recursive.contains(key);
        if params.is_empty() {
            // A recursive schema needs an explicit type to break TypeScript's inference cycle.
            let annotation = match recursive {
                true => format!(": z.ZodType<{}>", key.1),
                false => String::new(),
            };
            self.body.push_str(&format!(
                "{export}const {name}{annotation} = {expression};\n"
            ));
        } else {
            let bounds: Vec<_> = params
                .iter()
                .map(|parameter| format!("{parameter} extends z.ZodType"))
                .collect();
            let params: Vec<_> = params
                .iter()
                .map(|parameter| format!("{parameter}: {parameter}"))
                .collect();
            let returns = if recursive { ": z.ZodType" } else { "" };
            self.body.push_str(&format!(
                "{export}const {name} = <{}>({}){returns} => {expression};\n",
                bounds.join(", "),
                params.join(", ")
            ));
        }
    }

    fn declaration_schema(&mut self, definition: &TypeDefinition, params: &[String]) -> String {
        let context = definition.module_path.as_deref().unwrap_or_default();
        if let Some(override_type) = definition.use_type(NAMESPACE) {
            return match override_type {
                OwnedType::Literal(OwnedLiteral::String(code)) => format!("z.custom<{code}>()"),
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
            // `@TS::as_value` declares the sum as a same-named `as const` array.
            (OwnedType::Sum(_) | OwnedType::Intersection(_), None)
                if self.literal_values(inner, context).is_some() =>
            {
                self.literal_sum_schema(definition, inner, context)
            }
            (inner, None) => self.schema(inner, context, params),
        };
        self.refinements(definition, inner, &mut checks);
        let bigint = self.is_bigint(inner, context, 0);
        expression.push_str(&checks.render(bigint));
        if optional {
            expression.push_str(".optional()");
        }
        expression.push_str(&self.default(definition, bigint));
        expression
    }

    fn literal_values(&self, ty: &OwnedType, context: &str) -> Option<Vec<OwnedLiteral>> {
        let mut hierarchy = self.hierarchy.clone();
        hierarchy.set_current_module(context);
        hierarchy.literal_values(ty)
    }

    fn literal_sum_schema(
        &mut self,
        definition: &TypeDefinition,
        body: &OwnedType,
        context: &str,
    ) -> String {
        if !definition
            .annotations
            .iter()
            .any(|annotation| annotation.name == AS_VALUE_ANNOTATION)
        {
            return self.problem(format!(
                "literal sum '{}' is not tagged with @{AS_VALUE_ANNOTATION}",
                definition.name
            ));
        }
        let values = self.literal_values(body, context).unwrap_or_default();
        match values.is_empty() {
            true => "z.never()".to_string(),
            false if string_values(&values).is_some() => format!("z.enum({})", definition.name),
            false => format!("z.literal({})", definition.name),
        }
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
        let Some(annotation) = definition.annotations.iter().find(|annotation| {
            matches!(
                annotation.name.as_str(),
                ann::DEFAULT | ann::DEFAULT_IF_MISSING
            )
        }) else {
            return String::new();
        };
        let Some(argument) = annotation.type_argument(0) else {
            return String::new();
        };
        if matches!(argument, OwnedType::Named { name, arguments } if name == ty::NULL && arguments.is_empty())
        {
            // A missing value already parses as `undefined`, which is how TypeScript models `?T`.
            return String::new();
        }
        let set = matches!(
            definition.body.as_ref().map(|body| match body {
                OwnedType::Optional(inner) => inner.as_ref(),
                body => body,
            }),
            Some(OwnedType::Set(_))
        );
        match (js_value(argument, bigint), argument) {
            (Some(value), OwnedType::Tuple(_)) if set => {
                format!(".default(() => new Set({value}))")
            }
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
    fn refinements(&mut self, definition: &TypeDefinition, body: &OwnedType, checks: &mut Checks) {
        let set = matches!(body, OwnedType::Set(_));
        for annotation in &definition.annotations {
            let value = match annotation.type_argument(0) {
                Some(OwnedType::Literal(OwnedLiteral::Integer { value, .. })) => value.to_string(),
                Some(OwnedType::Literal(OwnedLiteral::Float { value, .. })) => value.to_string(),
                _ => String::new(),
            };
            let method = match annotation.name.as_str() {
                ann::MIN | ann::MINLEN => "min",
                ann::MAX | ann::MAXLEN => "max",
                ann::GT => "gt",
                ann::LT => "lt",
                ann::MULTIPLEOF => "multipleOf",
                ann::LEN if set => "size",
                ann::LEN => "length",
                ann::MATCH => {
                    for argument in &annotation.arguments {
                        if let AnnotationArgument::Regex(pattern) = argument {
                            checks.add("regex", pattern.clone());
                        }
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

    /// Whether the schema of `ty` may accept `undefined`; generic arguments may be optional.
    fn is_optional(&self, ty: &OwnedType, context: &str, params: &[String], depth: usize) -> bool {
        match ty {
            OwnedType::Optional(_) => true,
            OwnedType::Sum(items) => items
                .iter()
                .any(|item| matches!(item, OwnedType::Optional(_))),
            OwnedType::Named { name, arguments }
                if arguments.is_empty() && params.contains(name) =>
            {
                true
            }
            OwnedType::Generic { .. } => true,
            ty if depth < 32 => match declaration(self.hierarchy, ty, context, params) {
                Some(TypeDefinition {
                    module_path: Some(module_path),
                    body: Some(body),
                    generic_params,
                    ..
                }) => {
                    let generics: Vec<_> = generic_params
                        .iter()
                        .map(|parameter| parameter.name.clone())
                        .collect();
                    self.is_optional(body, module_path, &generics, depth + 1)
                }
                _ => false,
            },
            _ => false,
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
                ty::I64 | ty::I128 | ty::U64 | ty::U128 | ty::BIGINT | ty::INTEGER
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
            OwnedType::Set(set) => {
                format!("z.set({})", self.schema(&set.element_type, context, params))
            }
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
        if definition.module_path.is_none() {
            return self.builtin_schema(&definition.name, arguments, context, params);
        }
        let arguments = arguments
            .iter()
            .map(|argument| self.schema(argument, context, params))
            .collect();
        self.reference(definition, arguments)
    }

    fn builtin_schema(
        &mut self,
        name: &str,
        arguments: &[OwnedType],
        context: &str,
        params: &[String],
    ) -> String {
        if is_type_utility(name) {
            return self.utility_schema(name, arguments, context, params);
        }
        if let (ty::TAGGED, [base, _]) = (name, arguments) {
            return self.schema(base, context, params);
        }
        if name == ty::FORM {
            return format!("z.instanceof({})", self.form_type);
        }
        if let (ty::DICT, [key, value]) = (name, arguments) {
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
            ty::STRING
            | ty::DATE
            | ty::DURATION
            | ty::HOSTNAME
            | ty::IP
            | ty::IPV4
            | ty::IPV6
            | ty::SEMVER
            | ty::XML
            | ty::YAML
            | ty::JSON
            | ty::TOML
            | ty::CSV
            | ty::TSV => "z.string()",
            ty::DATETIME => "z.iso.datetime()",
            ty::UUID => "z.uuid()",
            ty::EMAIL => "z.email()",
            ty::URL => "z.url()",
            ty::BOOL => "z.boolean()",
            ty::NUMBER | ty::F32 | ty::F64 | ty::DECIMAL => "z.number()",
            ty::BIGINT | ty::INTEGER => "z.bigint()",
            ty::BINARY => "z.instanceof(Uint8Array)",
            ty::FILE => "z.instanceof(File)",
            ty::REGEX => "z.instanceof(RegExp)",
            local::SYMBOL | qualified::SYMBOL => "z.symbol()",
            ty::NEVER => "z.never()",
            ty::ANY => "z.any()",
            ty::NULL => "z.null()",
            _ => return self.problem(format!("type '{name}' has no Zod mapping")),
        };
        schema.to_string()
    }

    /// Applies Zod's own object method to an object target, otherwise expands the evaluated type.
    fn utility_schema(
        &mut self,
        name: &str,
        arguments: &[OwnedType],
        context: &str,
        params: &[String],
    ) -> String {
        let target = arguments.first();
        let hierarchy = self.hierarchy;
        if let Some(definition) =
            target.and_then(|target| declaration(hierarchy, target, context, params))
        {
            if !is_tagged(definition) {
                return self.untagged(definition);
            }
        }
        if let (ty::REQUIRED, [target]) = (name, arguments) {
            return match target {
                OwnedType::Optional(inner) => self.schema(inner, context, params),
                target if self.is_optional(target, context, params, 0) => {
                    format!("{}.nonoptional()", self.schema(target, context, params))
                }
                target => self.schema(target, context, params),
            };
        }
        let mut hierarchy = hierarchy.clone();
        hierarchy.set_current_module(context);
        let utility = OwnedType::Named {
            name: name.to_string(),
            arguments: arguments.to_vec(),
        };
        let evaluated = match hierarchy.evaluate_type(&utility) {
            Ok(OwnedType::Named {
                name: evaluated, ..
            }) if is_type_utility(evaluated.as_str()) => {
                return self.problem(format!("cannot evaluate type utility '{name}'"));
            }
            Ok(evaluated) => evaluated,
            Err(error) => return self.problem(error.to_string()),
        };
        let method = match (name, arguments) {
            (ty::PARTIAL, [_]) => Some(".partial()".to_string()),
            (ty::COMPLETE, [_]) => Some(".required()".to_string()),
            (ty::KEYOF, [_]) => Some(".keyof()".to_string()),
            (ty::PICK | ty::OMIT, [_, keys]) => {
                hierarchy.evaluate_type(keys).ok().and_then(|keys| {
                    let keys = match keys {
                        OwnedType::Sum(items) => items,
                        key => vec![key],
                    };
                    let mask = keys
                        .iter()
                        .map(|key| match key {
                            OwnedType::Literal(OwnedLiteral::String(key)) => {
                                Some(format!("{}: true", typescript_property_name(key)))
                            }
                            _ => None,
                        })
                        .collect::<Option<Vec<_>>>()?;
                    Some(format!(
                        ".{}({{ {} }})",
                        if name == ty::PICK { "pick" } else { "omit" },
                        mask.join(", ")
                    ))
                })
            }
            _ => None,
        };
        if let (Some(method), Some(target)) = (method, target) {
            if self.is_object(target, context, params, 0) {
                let base = self.schema(target, context, params);
                // Emitting the target can reveal that it is recursive and typed as `z.ZodType`.
                if self.is_object(target, context, params, 0) {
                    return format!("{base}{method}");
                }
            }
        }
        self.schema(&evaluated, context, params)
    }

    /// Whether the schema of `ty` is a plain `z.object`, so object methods apply to it.
    fn is_object(&self, ty: &OwnedType, context: &str, params: &[String], depth: usize) -> bool {
        if depth > 32 {
            return false;
        }
        let hierarchy = self.hierarchy;
        let (definition, arguments) = match ty {
            OwnedType::Struct(_) => return true,
            OwnedType::Named { name, arguments } if !params.contains(name) => {
                (hierarchy.get_type_from(Some(context), name), arguments)
            }
            OwnedType::Qualified {
                module_path,
                name,
                arguments,
            } => (
                hierarchy.get_type_in(module_path.as_deref(), name),
                arguments,
            ),
            _ => return false,
        };
        let Some(definition) = definition else {
            return false;
        };
        let Some(module_path) = definition.module_path.as_deref() else {
            return ty::STRUCT_UTILITIES.contains(&definition.name.as_str())
                && arguments
                    .first()
                    .is_some_and(|target| self.is_object(target, context, params, depth + 1));
        };
        let key = (module_path.to_string(), definition.name.clone());
        let generics: Vec<_> = definition
            .generic_params
            .iter()
            .map(|parameter| parameter.name.clone())
            .collect();
        is_tagged(definition)
            && !self.stack.contains(&key)
            && !self.recursive.contains(&key)
            && definition.use_type(NAMESPACE).is_none()
            && !definition.annotations.iter().any(|annotation| {
                matches!(
                    annotation.name.as_str(),
                    ann::DEFAULT | ann::DEFAULT_IF_MISSING
                )
            })
            && definition
                .body
                .as_ref()
                .is_some_and(|body| self.is_object(body, module_path, &generics, depth + 1))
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
        let field = |name: &str, default| {
            definition
                .annotations
                .iter()
                .find(|annotation| annotation.name == name)
                .and_then(|annotation| match annotation.type_argument(0) {
                    Some(OwnedType::Literal(OwnedLiteral::String(value))) => Some(value.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| String::from(default))
        };
        let names = (
            field(qualified::ENUM_DISCRIMINANT, DEFAULT_ENUM_DISCRIMINANT),
            field(qualified::ENUM_VALUE, DEFAULT_ENUM_VALUE),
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
        ty::CHAR => ("z.string()", &[("length", "1")]),
        ty::I4 => (INT, &[("min", "-8"), ("max", "7")]),
        ty::I8 => (INT, &[("min", "-128"), ("max", "127")]),
        ty::I16 => (INT, &[("min", "-32768"), ("max", "32767")]),
        ty::I32 => (INT, &[("min", "-2147483648"), ("max", "2147483647")]),
        ty::U4 => (INT, &[("min", "0"), ("max", "15")]),
        ty::U8 => (INT, &[("min", "0"), ("max", "255")]),
        ty::U16 => (INT, &[("min", "0"), ("max", "65535")]),
        ty::U32 => (INT, &[("min", "0"), ("max", "4294967295")]),
        ty::I64 => (
            BIG,
            &[
                ("min", "-9223372036854775808"),
                ("max", "9223372036854775807"),
            ],
        ),
        ty::U64 => (BIG, &[("min", "0"), ("max", "18446744073709551615")]),
        ty::I128 => (
            BIG,
            &[
                ("min", "-170141183460469231731687303715884105728"),
                ("max", "170141183460469231731687303715884105727"),
            ],
        ),
        ty::U128 => (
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
        OwnedType::Named { name, arguments } if name == ty::NULL && arguments.is_empty() => {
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

/// Quoted values of literals that are all strings.
fn string_values(values: &[OwnedLiteral]) -> Option<Vec<String>> {
    values
        .iter()
        .map(|value| match value {
            OwnedLiteral::String(value) => Some(typescript_string_literal(value)),
            _ => None,
        })
        .collect()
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
    fn forms_and_tags_validate_only_the_runtime_container_and_base() {
        let source = "pub type Request = { body: form<string>, id: tagged<string, bool>, attachment: file } @TS::zod();";
        let (out, errors) = generate_module(&[("test", source, &[])], "test");
        assert!(errors.is_empty(), "{errors:#?}");
        assert!(out.contains("z.instanceof(FormData)"), "{out}");
        assert!(out.contains("z.instanceof(File)"), "{out}");
        assert!(out.contains("z.string()"), "{out}");
        assert!(out.contains("$Tagged<string, boolean>"), "{out}");
    }

    #[test]
    fn pub_types_export_schemas_built_from_tagged_sub_types() {
        let source = concat!(
            "type Name = string @minlen(1) @maxlen(20) @match(/^[a-z]+$/) @TS::zod(); ",
            "type Age = u8 @min(13) @TS::zod(); ",
            "type Role = |\"admin\" | \"user\" @TS::as_value @TS::zod(); ",
            "type Shape = enum { Circle: f64, Square: Name } ",
            "@TS::enum_discriminant(\"type\") @TS::zod(); ",
            "type Level = enum { Low: 1, High: 2 } @TS::zod(); ",
            "type Box<T> = { value: T } @TS::zod(); ",
            "type Pair = [string, ?i32] @TS::zod(); ",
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
            "const RoleZodSchema = z.enum(Role);\n",
            concat!(
                "const ShapeZodSchema = z.union([",
                "z.object({ type: z.literal(\"Circle\"), value: z.number() }), ",
                "z.object({ type: z.literal(\"Square\"), value: NameZodSchema })]);\n"
            ),
            "const LevelZodSchema = z.union([z.literal(1), z.literal(2)]);\n",
            "const BoxZodSchema = <T extends z.ZodType>(T: T) => z.object({ value: T });\n",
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
    fn literal_sums_need_as_value_for_zod() {
        let source = concat!(
            "pub type VttReleaseTypeName = | \"RT8\" | \"RT6_2\" | \"Dev\" @TS::as_value @TS::zod; ",
            "pub type CriterionReleaseType = | VttReleaseTypeName | \"Common\" @TS::as_value @TS::zod; ",
            "pub type Level = | 1 | 2 @TS::as_value @TS::zod; ",
            "pub type Plain = | \"a\" | \"b\" @TS::zod;",
        );
        let (output, errors) = generate_module(&[("index", source, &[])], "index");
        for expected in [
            "export const VttReleaseTypeNameZodSchema = z.enum(VttReleaseTypeName);\n",
            "export const CriterionReleaseTypeZodSchema = z.enum(CriterionReleaseType);\n",
            "export const LevelZodSchema = z.literal(Level);\n",
        ] {
            assert!(output.contains(expected), "missing {expected}\n{output}");
        }
        assert_eq!(errors.len(), 1, "{errors:#?}");
        assert!(
            errors[0]
                .message
                .contains("literal sum 'Plain' is not tagged with @TS::as_value"),
            "{errors:#?}"
        );
    }

    #[test]
    fn defaults_and_merged_bounds() {
        let source = concat!(
            "type Port = u16 @default(8080) @TS::zod(); ",
            "type Flag = ?bool @defaultIfMissing(true) @TS::zod(); ",
            "type Maybe = ?string @defaultIfMissing(null) @TS::zod(); ",
            "type Tags = ?string[] @defaultIfMissing([\"a\"]) @TS::zod(); ",
            "type Options = { debug: ?bool } @defaultIfMissing({ debug: true }) @TS::zod(); ",
            "type Big = u64 @min(1) @max(10) @max(20) @default(5) @TS::zod(); ",
            "type Technique = |\"a\" | \"b\" @TS::as_value @default(\"b\") @TS::zod(); ",
            "type Picked = set<Technique> @default([\"a\"]) @TS::zod(); ",
            "type Config = { port: Port, flag: Flag, maybe: Maybe, tags: Tags, ",
            "options: Options, big: Big, technique: Technique, picked: Picked, at: datetime } @TS::zod();",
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
            "const TechniqueZodSchema = z.enum(Technique).default(\"b\");\n",
            "const PickedZodSchema = z.set(TechniqueZodSchema).default(() => new Set([\"a\"]));\n",
            "at: z.iso.datetime() });\n",
        ] {
            assert!(output.contains(expected), "missing {expected}\n{output}");
        }
    }

    #[test]
    fn only_pub_types_export_their_schema() {
        let source = concat!(
            "pub type Address = { city: string } @TS::zod(); ",
            "type User = { home: Address, work: ?Address } @TS::zod();",
        );
        let (output, errors) = generate_module(&[("index", source, &[])], "index");
        assert!(errors.is_empty(), "{errors:#?}");
        assert!(
            output.contains(concat!(
                "export const AddressZodSchema = z.object({ city: z.string() });\n",
                "const UserZodSchema = z.object({ home: AddressZodSchema, ",
                "work: AddressZodSchema.optional() });\n"
            )),
            "{output}"
        );
    }

    #[test]
    fn recursive_types_use_lazy_schemas_with_an_explicit_type() {
        let source = concat!(
            "pub type Tree = { children: Tree[], parent: ?Node } @TS::zod(); ",
            "type Node = { tree: Tree } @TS::zod();",
        );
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
    fn imported_schemas_are_imported_from_their_declaring_module() {
        let shared = concat!(
            "pub type Id = string @TS::zod(); ",
            "pub type Code = string @match(/^[A-Z]+$/) @TS::zod(); ",
            "pub type Technique = |\"a\" | \"b\" @TS::as_value @TS::zod();",
        );
        let index = "pub type Item = { id: Id, code: Code, technique: Technique } @TS::zod();";
        let imports: &[(&str, &[&str])] = &[("shared", &["Id", "Code", "Technique"])];
        let modules = [
            ("shared", shared, &[] as Imports),
            ("index", index, imports),
        ];

        let (output, errors) = generate_module(&modules, "index");
        assert!(errors.is_empty(), "{errors:#?}");
        assert!(
            output.contains(concat!(
                "import z from \"zod\";\n",
                "import { IdZodSchema, CodeZodSchema, TechniqueZodSchema } from \"./shared\";\n"
            )),
            "{output}"
        );
        assert!(
            output.contains(concat!(
                "export const ItemZodSchema = z.object({ id: IdZodSchema, ",
                "code: CodeZodSchema, technique: TechniqueZodSchema });\n"
            )),
            "{output}"
        );
        assert_eq!(output.matches("ZodSchema = ").count(), 1, "{output}");

        let (output, errors) = generate_module(&modules, "shared");
        assert!(errors.is_empty(), "{errors:#?}");
        for expected in [
            "export const IdZodSchema = z.string();\n",
            "export const CodeZodSchema = z.string().regex(/^[A-Z]+$/);\n",
            "export const TechniqueZodSchema = z.enum(Technique);\n",
        ] {
            assert!(output.contains(expected), "missing {expected}\n{output}");
        }
    }

    #[test]
    fn untagged_dependencies_are_errors() {
        let shared = "pub type Point = { x: f64 };";
        let index = concat!(
            "type Local = string; ",
            "pub type Item = { a: Point, b: Point, c: Local } @TS::zod();",
        );
        let imports: &[(&str, &[&str])] = &[("shared", &["Point"])];
        let (output, errors) = generate_module(
            &[("shared", shared, &[]), ("index", index, imports)],
            "index",
        );
        let messages: Vec<_> = errors.iter().map(|error| error.message.as_str()).collect();
        assert_eq!(
            messages,
            [
                "Zod schema for 'Item': dependency 'Point' (module 'shared') is not tagged with @TS::zod()",
                "Zod schema for 'Item': dependency 'Local' is not tagged with @TS::zod()",
            ],
        );
        assert!(
            errors
                .iter()
                .all(|error| error.severity == XenoDiagSeverity::Err),
            "{errors:#?}"
        );
        assert!(!output.contains("PointZodSchema"), "{output}");
    }

    #[test]
    fn object_utilities_use_zod_object_methods() {
        let shared = "pub type Point = { x: f64, y: ?f64 } @TS::zod();";
        let index = concat!(
            "pub type Patch = Partial<Point> @TS::zod(); ",
            "type Only = Pick<Point, \"x\"> @TS::zod(); ",
            "type Rest = Omit<Point, \"x\"> @TS::zod(); ",
            "type Full = Complete<Patch> @TS::zod(); ",
            "type Keys = Keyof<Point> @TS::zod(); ",
            "type Defaulted = { a: string } @default({ a: \"a\" }) @TS::zod(); ",
            "type Expanded = Partial<Defaulted> @TS::zod();",
        );
        let imports: &[(&str, &[&str])] = &[("shared", &["Point"])];
        let (output, errors) = generate_module(
            &[("shared", shared, &[]), ("index", index, imports)],
            "index",
        );
        assert!(errors.is_empty(), "{errors:#?}");
        for expected in [
            "import { PointZodSchema } from \"./shared\";\n",
            "export const PatchZodSchema = PointZodSchema.partial();\n",
            "const OnlyZodSchema = PointZodSchema.pick({ x: true });\n",
            "const RestZodSchema = PointZodSchema.omit({ x: true });\n",
            "const FullZodSchema = PatchZodSchema.required();\n",
            "const KeysZodSchema = PointZodSchema.keyof();\n",
            // `.default()` wraps the object, so the utility is expanded instead.
            "const ExpandedZodSchema = z.object({ a: z.string().optional() });\n",
        ] {
            assert!(output.contains(expected), "missing {expected}\n{output}");
        }
    }

    #[test]
    fn required_removes_optionality() {
        let source = concat!(
            "type Name = string @TS::zod(); ",
            "type MaybeName = ?string @TS::zod(); ",
            "pub type A = Required<?Name> @TS::zod(); ",
            "pub type B = Required<MaybeName> @TS::zod(); ",
            "pub type C = Required<Name> @TS::zod();",
        );
        let (output, errors) = generate_module(&[("index", source, &[])], "index");
        assert!(errors.is_empty(), "{errors:#?}");
        for expected in [
            "export const AZodSchema = NameZodSchema;\n",
            "export const BZodSchema = MaybeNameZodSchema.nonoptional();\n",
            "export const CZodSchema = NameZodSchema;\n",
        ] {
            assert!(output.contains(expected), "missing {expected}\n{output}");
        }
    }

    #[test]
    fn untagged_utility_targets_are_errors() {
        let source = concat!(
            "type Point = { x: f64 }; ",
            "pub type Patch = Partial<Point> @TS::zod();",
        );
        let (_, errors) = generate_module(&[("index", source, &[])], "index");
        let messages: Vec<_> = errors.iter().map(|error| error.message.as_str()).collect();
        assert_eq!(
            messages,
            ["Zod schema for 'Patch': dependency 'Point' is not tagged with @TS::zod()"],
        );
    }

    #[test]
    fn modules_without_tags_do_not_import_zod() {
        let (output, errors) = generate_module(&[("index", "type A = string;", &[])], "index");
        assert!(errors.is_empty(), "{errors:#?}");
        assert!(!output.contains("zod"), "{output}");
    }
}
