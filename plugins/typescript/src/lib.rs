use std::collections::{
    BTreeMap,
    HashMap,
    HashSet,
};
use std::fs;
use std::path::PathBuf;
use xenomorph_common::plugin_names;

use xenomorph_common::config::{
    Config,
    ConfigValue,
};
use xenomorph_common::parser::{
    Annotation,
    Declaration,
    Expr,
    FloatSize,
    IntLiteral,
    KeyValExpr,
    Literal,
    SimpleType,
    Type,
    XenoType,
};
use xenomorph_common::plugins::XenoPlugin;
use xenomorph_common::semantic::{
    annotation_names as ann,
    required_form_type_diagnostic,
    simple_to_owned_type,
    type_names as ty,
    type_to_owned_type,
    unsupported_target_type_diagnostic,
    use_type_override,
    AnalyzerListener,
    OwnedLiteral,
    OwnedType,
    ScopeInfo,
    TypeDefinition,
    TypeHierarchy,
    XenoAnnotation,
    XenoAnnotationKind,
    XenoConstraint,
    XenoParam,
    XenoParent,
    XenoType as SemanticType,
    ANY_TARGET_PARAM,
    ENUM,
    KEY_TRAIT,
    STRING_VALUE_PARAM,
    USETYPE,
};
use xenomorph_common::utils::{
    extract_documentation,
    prepare_output_folder,
    relative_module_path,
};
use xenomorph_common::{
    TokenData,
    XenoDiagSeverity,
    XenoDiagnostic,
};

mod zod;

// ── Plugin registration ─────────────────────────────────────────────

plugin_names! {
    "TS",
    SYMBOL => "symbol",
    ENUM_DISCRIMINANT => "enum_discriminant",
    ENUM_VALUE => "enum_value",
    ZOD => "zod",
    AS_VALUE => "as_value",
}

static NAME: &str = "typescript";
static VERSION: &str = env!("CARGO_PKG_VERSION");
static PLUGIN: XenoPlugin = XenoPlugin {
    name: NAME,
    namespace: NAMESPACE,
    version: VERSION,
    initialize: None,
    shutdown: None,
    provide_types: Some(provide_types),
    provide_annotations: Some(provide_annotations),
    provide_custom_declarations: None,
    provide_config_schema: Some(provide_config_schema),
    register_generator: Some(create_generator),
    register_analyzer: Some(create_analyzer),
};

static SYMBOL: SemanticType = SemanticType {
    name: local::SYMBOL,
    documentation: Some("The JavaScript symbol primitive."),
    generic_params: None,
    parents: Some(&[XenoParent::Trait(&KEY_TRAIT)]),
};

static TYPESCRIPT_TYPES: &[&SemanticType] = &[&SYMBOL];

fn provide_types() -> &'static [&'static SemanticType] {
    TYPESCRIPT_TYPES
}

static ENUM_TARGET_PARAM: XenoParam = XenoParam {
    name: "self",
    constraint: XenoConstraint::Trait(&ENUM),
    optional: false,
};

static ENUM_DISCRIMINANT: XenoAnnotation = XenoAnnotation {
    name: local::ENUM_DISCRIMINANT,
    documentation: Some(
        "Names the discriminant field of a tagged-union enum, e.g. `@TS::enum_discriminant(\"type\")`. Defaults to `kind`.",
    ),
    kind: XenoAnnotationKind::Meta,
    params: &[&ENUM_TARGET_PARAM, &STRING_VALUE_PARAM],
    variadic: false,
};

static ENUM_VALUE: XenoAnnotation = XenoAnnotation {
    name: local::ENUM_VALUE,
    documentation: Some(
        "Names the payload field of a tagged-union enum, e.g. `@TS::enum_value(\"data\")`. Defaults to `value`.",
    ),
    kind: XenoAnnotationKind::Meta,
    params: &[&ENUM_TARGET_PARAM, &STRING_VALUE_PARAM],
    variadic: false,
};

static ZOD: XenoAnnotation = XenoAnnotation {
    name: local::ZOD,
    documentation: Some(
        "Generates an exported Zod schema `<Type>ZodSchema` for this declaration, plus module-private schemas for the types it references.",
    ),
    kind: XenoAnnotationKind::Meta,
    params: &[&ANY_TARGET_PARAM],
    variadic: false,
};

static AS_VALUE: XenoAnnotation = XenoAnnotation {
    name: local::AS_VALUE,
    documentation: Some(
        "Generates a literal sum as a constant array `const T = [...] as const` with `type T = (typeof T)[number]`. Values keep declaration order; repeated values keep their first occurrence.",
    ),
    kind: XenoAnnotationKind::Meta,
    params: &[&ANY_TARGET_PARAM],
    variadic: false,
};

pub(crate) const AS_VALUE_ANNOTATION: &str = qualified::AS_VALUE;

const DEFAULT_ENUM_DISCRIMINANT: &str = "kind";
const DEFAULT_ENUM_VALUE: &str = "value";

fn provide_annotations() -> &'static [&'static XenoAnnotation] {
    static ANNOTATIONS: &[&XenoAnnotation] =
        &[&USETYPE, &ENUM_DISCRIMINANT, &ENUM_VALUE, &ZOD, &AS_VALUE];
    ANNOTATIONS
}

fn as_value_annotation<'a>(annotations: &'a [Annotation], source: &str) -> Option<&'a Annotation> {
    annotations
        .iter()
        .find(|annotation| annotation.ident.text(source) == AS_VALUE_ANNOTATION)
}

/// The string argument of a qualified enum annotation, with its name token.
fn enum_field_annotation<'a>(
    annotations: &'a [Annotation],
    name: &str,
    source: &str,
) -> Option<(&'a str, TokenData)> {
    annotations
        .iter()
        .find(|annotation| annotation.ident.text(source) == name)
        .and_then(|annotation| match annotation.params.first() {
            Some(Expr::Type(Type::Simple(SimpleType::Literal(Literal::String(value, _))))) => {
                Some((value.as_str(), annotation.ident))
            }
            _ => None,
        })
}

/// The discriminant and payload field names of a tagged-union enum.
fn enum_field_names<'a>(annotations: &'a [Annotation], source: &str) -> (&'a str, &'a str) {
    let field = |name, default| {
        enum_field_annotation(annotations, name, source).map_or(default, |(value, _)| value)
    };
    (
        field(qualified::ENUM_DISCRIMINANT, DEFAULT_ENUM_DISCRIMINANT),
        field(qualified::ENUM_VALUE, DEFAULT_ENUM_VALUE),
    )
}

fn create_analyzer(_config: &Config) -> Box<dyn for<'a> AnalyzerListener<'a>> {
    Box::new(TsAnalyzer::default())
}

#[derive(Default)]
struct TsAnalyzer {
    source: String,
    type_hierarchy: TypeHierarchy,
}

impl<'src> AnalyzerListener<'src> for TsAnalyzer {
    fn set_source(&mut self, source: &str) {
        self.source.clear();
        self.source.push_str(source);
    }

    fn on_before_module(&mut self, scope: &ScopeInfo) {
        self.type_hierarchy = scope.type_hierarchy.clone();
    }

    fn on_before_type(&mut self, ty: &XenoType, errors: &mut Vec<XenoDiagnostic>) {
        let source = self.source.as_str();
        if let Some(annotation) = as_value_annotation(&ty.1, source) {
            let owned = type_to_owned_type(&ty.0, source);
            if self.type_hierarchy.literal_values(&owned).is_none() {
                errors.push(XenoDiagnostic {
                    tags: vec![],
                    location: annotation.ident,
                    message: format!(
                        "@{AS_VALUE_ANNOTATION} requires a sum of literals, found '{}'.",
                        owned.display_name()
                    ),
                    severity: XenoDiagSeverity::Err,
                });
            }
        }
        let (discriminant, value) = enum_field_names(&ty.1, source);
        if discriminant != value {
            return;
        }
        let location = enum_field_annotation(&ty.1, qualified::ENUM_VALUE, source)
            .or_else(|| enum_field_annotation(&ty.1, qualified::ENUM_DISCRIMINANT, source))
            .map(|(_, token)| token);
        if let Some(location) = location {
            errors.push(XenoDiagnostic {
                tags: vec![],
                location,
                message: format!(
                    "TypeScript enum discriminant and value fields must differ; both are '{discriminant}'."
                ),
                severity: XenoDiagSeverity::Err,
            });
        }
    }
}

fn provide_config_schema() -> &'static str {
    r#"{
        "type": "object",
        "description": "TypeScript type declaration generator.",
        "properties": {
            "form_type": {
                "type": "string", "default": "FormData",
                "pattern": "^[a-zA-Z_$][a-zA-Z0-9_$]*(\\.[a-zA-Z_$][a-zA-Z0-9_$]*)*$",
                "description": "Form container in scope. Zod requires a runtime constructor."
            },
            "form_generic": {
                "type": "boolean", "default": false,
                "description": "Use the configured container's native type parameter instead of branding it."
            },
            "output": {
                "type": "string",
                "description": "Output directory for generated .ts files, relative to the workspace root. If omitted, files are written next to their .xen sources."
            },
            "override_output_folder": {
                "type": "boolean",
                "description": "Delete and recreate the configured output directory before writing generated files.",
                "default": false
            }
        },
        "additionalProperties": false
    }"#
}

fn create_generator(config: &Config) -> Box<dyn for<'a> AnalyzerListener<'a>> {
    Box::new(configured_generator(config))
}

fn configured_generator(config: &Config) -> TsGenerator {
    let mut generator = TsGenerator::new();
    generator.workdir = config.workdir.clone();
    let plugin_configs = &config.plugins.config;
    if let Some(ConfigValue::Table(ts_config)) = plugin_configs.get(NAME) {
        if let Some(value) = ts_config.get("form_type") {
            generator.form_type = value
                .as_str()
                .filter(|name| name.split('.').all(is_typescript_identifier_name))
                .map(str::to_owned)
                .ok_or("Set plugins.typescript.form_type to a qualified type name.");
        }
        generator.form_generic = matches!(
            ts_config.get("form_generic"),
            Some(ConfigValue::Boolean(true))
        );
        if let Some(ConfigValue::String(output)) = ts_config.get("output") {
            generator.output_dir = Some(PathBuf::from(output));
        }
        if let Some(ConfigValue::Boolean(override_output_folder)) =
            ts_config.get("override_output_folder")
        {
            generator.override_output_folder = *override_output_folder;
        }
    }
    generator
}

xenomorph_common::export_plugin!(PLUGIN);

// ── Generator listener ──────────────────────────────────────────────

// All modules must use the same symbol, not a fresh nominal identity per file.
const TAG_MODULE: &str = "$xeno-tags";
const TAG_SOURCE: &str = "// Auto-generated by xenomorph-typescript — do not edit.\n\ndeclare const tag: unique symbol;\nexport type Tagged<Base, Tag> = Base & { readonly [tag]: Tag };\n";

struct TsGenerator {
    form_type: Result<String, &'static str>,
    form_generic: bool,
    needs_tags: bool,
    source: String,
    workdir: PathBuf,
    out: String,
    abs_path: PathBuf,
    module_path: String,
    /// Output directory override from `[plugins.typescript].output`.
    /// If None, writes .ts files next to the .xen source files.
    output_dir: Option<PathBuf>,
    override_output_folder: bool,
    /// Imported types keyed by module path, for generating destructured imports.
    imported_types: HashMap<String, Vec<String>>,
    import_selections: HashMap<String, Vec<String>>,
    /// Complete semantic graph used to distinguish generated declarations
    /// from static types that require an explicit TypeScript mapping.
    type_hierarchy: TypeHierarchy,
    /// Nesting depth while walking annotation arguments, which are metadata
    /// rather than emitted TypeScript value types.
    annotation_depth: usize,
}

impl TsGenerator {
    fn new() -> Self {
        Self {
            form_type: Ok("FormData".into()),
            form_generic: false,
            needs_tags: false,
            source: String::new(),
            workdir: PathBuf::new(),
            out: String::new(),
            abs_path: PathBuf::new(),
            module_path: String::new(),
            override_output_folder: false,
            output_dir: None,
            imported_types: HashMap::new(),
            import_selections: HashMap::new(),
            type_hierarchy: TypeHierarchy::default(),
            annotation_depth: 0,
        }
    }
}

impl<'src> AnalyzerListener<'src> for TsGenerator {
    fn set_source(&mut self, source: &str) {
        self.source.clear();
        self.source.push_str(source);
    }
    fn on_before_module(&mut self, scope: &ScopeInfo) {
        self.abs_path = scope.abs_path.clone();
        self.module_path = scope.module_path.clone();
        self.imported_types = scope.imported_types.clone();
        self.import_selections = scope.import_selections.clone();
        self.type_hierarchy = scope.type_hierarchy.clone();
        self.annotation_depth = 0;
        self.out.clear();
        self.out
            .push_str("// Auto-generated by xenomorph-typescript — do not edit.\n\n");
    }

    fn on_before_ast(
        &mut self,
        ast: &[Declaration],
        errors: &mut Vec<xenomorph_common::XenoDiagnostic>,
    ) {
        let form_type = self.form_type.as_deref().unwrap_or("FormData");
        let zod = zod::generate(
            ast,
            &self.source,
            &self.module_path,
            &self.type_hierarchy,
            form_type,
            errors,
        );
        // Re-exports use `export ... from`, so only names local declarations reference need an import.
        let used = referenced_type_names(ast, &self.source);
        let mut imports: Vec<_> = self.imported_types.iter().collect();
        imports.sort_by_key(|(left, _)| *left);
        for (import_path, names) in imports {
            let names: Vec<&str> = names
                .iter()
                .map(String::as_str)
                .filter(|name| used.contains(name))
                .collect();
            if !names.is_empty() {
                self.out.push_str(&format!(
                    "import type {{ {} }} from \"{}\";\n",
                    names.join(", "),
                    ts_import_specifier(&self.module_path, import_path)
                ));
            }
        }
        if let Some(zod) = &zod {
            self.out.push_str(&zod.imports);
        }

        self.needs_tags =
            used.contains(ty::TAGGED) || (used.contains(ty::FORM) && !self.form_generic);
        if self.needs_tags {
            let from = ts_import_specifier(&self.module_path, TAG_MODULE);
            self.out.push_str(&format!(
                "import type {{ Tagged as $Tagged }} from \"{from}\";\n"
            ));
        }
        if used.contains(ty::FORM) {
            let target = if self.form_generic {
                format!("{form_type}<T>")
            } else {
                format!("$Tagged<{form_type}, T>")
            };
            self.out
                .push_str(&format!("type $TypedForm<T> = {target};\n\n"));
        }

        // Generate type declarations
        for decl in ast {
            if let Declaration::Import {
                public: Some(_),
                path,
                names,
                ..
            } = decl
            {
                let mut exports: BTreeMap<String, Vec<(String, bool)>> = BTreeMap::new();
                let selected: Vec<_> = names
                    .iter()
                    .flat_map(|name| {
                        if name.text(&self.source) == "*" {
                            self.import_selections
                                .get(&path.join("/"))
                                .into_iter()
                                .flatten()
                                .map(String::as_str)
                                .collect()
                        } else {
                            vec![name.text(&self.source)]
                        }
                    })
                    .collect();
                for text in selected {
                    if let Some(definition) = self.type_hierarchy.get_type(text) {
                        if let Some(path) = definition.module_path.clone() {
                            exports
                                .entry(path)
                                .or_default()
                                .extend(reexport_specifiers(text, definition));
                        }
                    }
                }
                for (path, specifiers) in exports {
                    let from = ts_import_specifier(&self.module_path, &path);
                    if specifiers.iter().all(|(_, type_only)| *type_only) {
                        let names: Vec<_> = specifiers.into_iter().map(|(name, _)| name).collect();
                        self.out.push_str(&format!(
                            "export type {{ {} }} from \"{from}\";\n",
                            names.join(", ")
                        ));
                    } else {
                        let names: Vec<_> = specifiers
                            .into_iter()
                            .map(|(name, type_only)| match type_only {
                                true => format!("type {name}"),
                                false => name,
                            })
                            .collect();
                        self.out.push_str(&format!(
                            "export {{ {} }} from \"{from}\";\n",
                            names.join(", ")
                        ));
                    }
                }
            }
            if let Declaration::Type {
                docs,
                name,
                generics,
                ty: t,
                public,
                ..
            } = decl
            {
                generate_type_decl_in(
                    &mut self.out,
                    docs,
                    name.text(&self.source),
                    generics.as_deref(),
                    t,
                    public.is_some(),
                    TsContext {
                        source: &self.source,
                        hierarchy: &self.type_hierarchy,
                    },
                );
            }
        }
        if let Some(zod) = zod {
            self.out.push_str(&zod.body);
        }
    }

    fn on_before_decl(&mut self, decl: &Declaration, errors: &mut Vec<XenoDiagnostic>) {
        if let Declaration::Type { name, generics, .. } = decl {
            report_typescript_keyword(name, "type", errors, &self.source);
            for (generic, _) in generics.as_deref().unwrap_or_default() {
                report_typescript_keyword(generic, "generic parameter", errors, &self.source);
            }
        }
    }

    fn on_simple_type(&mut self, ty: &SimpleType, errors: &mut Vec<XenoDiagnostic>) {
        if self.annotation_depth == 0 {
            if let Some(diagnostic) = required_form_type_diagnostic(
                "TypeScript",
                self.form_type.as_ref().err().copied(),
                ty,
                &self.type_hierarchy,
                &self.source,
            ) {
                errors.push(diagnostic);
            }
            if let Some(diagnostic) = unsupported_target_type_diagnostic(
                "TypeScript",
                ty,
                &self.type_hierarchy,
                &self.source,
                has_native_typescript_mapping,
            ) {
                errors.push(diagnostic);
            }
        }

        let literal = match ty.inner() {
            SimpleType::Literal(literal) => literal,
            _ => return,
        };
        if let Literal::Float(float) = literal {
            if !xenomorph_common::parser::decimal_roundtrips_as(&float.value, FloatSize::F64) {
                errors.push(XenoDiagnostic {
                    tags: vec![],
                    location: float.cast.unwrap_or(float.token),
                    message: format!(
                        "TypeScript cannot represent floating-point literal '{}' exactly with its built-in number type.",
                        float.token.text(&self.source)
                    ),
                    severity: XenoDiagSeverity::Err,
                });
            }
        }
    }

    fn on_before_annotation(
        &mut self,
        _name: &TokenData,
        _args: &[Expr],
        _errors: &mut Vec<XenoDiagnostic>,
    ) {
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

    fn on_after_module(&mut self, scope: &ScopeInfo) {
        let out_path = match &self.output_dir {
            Some(dir) => {
                let target_root =
                    match prepare_output_folder(&self.workdir, dir, self.override_output_folder) {
                        Ok(path) => path,
                        Err(error) => {
                            eprintln!("✗ {} — {error}", scope.module_path);
                            return;
                        }
                    };
                let filename = format!(
                    "{}.ts",
                    scope
                        .module_path
                        .replace('/', std::path::MAIN_SEPARATOR_STR)
                );
                let path = target_root.join(filename);
                if let Some(parent) = path.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                path
            }
            None => self.abs_path.with_extension("ts"),
        };
        if self.needs_tags {
            let depth = scope.module_path.split('/').count();
            let Some(root) = out_path.ancestors().nth(depth) else {
                eprintln!("✗ {} — cannot locate tag module root", scope.module_path);
                return;
            };
            let path = root.join(format!("{TAG_MODULE}.ts"));
            if let Err(error) = write_tag_module(&path) {
                eprintln!("✗ {} — {error}", path.display());
                return;
            }
        }
        match fs::write(&out_path, &self.out) {
            Ok(_) => println!("✓ {} → {}", scope.module_path, out_path.display()),
            Err(e) => eprintln!("✗ {} — failed to write: {}", scope.module_path, e),
        }
    }
}

fn write_tag_module(path: &std::path::Path) -> std::io::Result<()> {
    use std::io::Write;
    match fs::File::create_new(path) {
        Ok(mut file) => file.write_all(TAG_SOURCE.as_bytes()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            if fs::read_to_string(path)?.replace("\r\n", "\n") == TAG_SOURCE {
                Ok(())
            } else {
                Err(error)
            }
        }
        Err(error) => Err(error),
    }
}

// ── Type declaration generation ─────────────────────────────────────

struct TsContext<'a> {
    source: &'a str,
    hierarchy: &'a TypeHierarchy,
}

#[cfg(test)]
fn generate_type_decl(
    out: &mut String,
    docs: &Option<String>,
    name: &str,
    generics: Option<&[(TokenData, Option<TokenData>)]>,
    t: &XenoType,
    source: &str,
    public: bool,
) {
    generate_type_decl_in(
        out,
        docs,
        name,
        generics,
        t,
        public,
        TsContext {
            source,
            hierarchy: &TypeHierarchy::default(),
        },
    );
}

fn generate_type_decl_in(
    out: &mut String,
    docs: &Option<String>,
    name: &str,
    generics: Option<&[(TokenData, Option<TokenData>)]>,
    t: &XenoType,
    public: bool,
    context: TsContext<'_>,
) {
    let TsContext { source, hierarchy } = context;
    let export = if public { "export " } else { "" };
    let annotations: Vec<String> =
        t.1.iter()
            .map(|value| format_annotation(value, source))
            .collect();
    let deprecated =
        t.1.iter()
            .find(|annotation| annotation.ident.text(source) == ann::DEPRECATED);
    let generic_params = format_generic_params(generics, source);

    // JSDoc
    if docs.is_some() || !annotations.is_empty() {
        out.push_str("/**\n");
        if let Some(doc) = docs {
            for line in doc.lines() {
                out.push_str(&format!(" * {line}\n"));
            }
        }
        for ann in &annotations {
            for line in ann.lines() {
                out.push_str(&format!(" * {line}\n"));
            }
        }
        out.push_str(" */\n");
    }

    if let Some(Expr::Type(override_type)) = use_type_override(&t.1, NAMESPACE, source) {
        let ts = match override_type {
            Type::Simple(SimpleType::Literal(Literal::String(code, _))) => code.clone(),
            other => type_to_ts(other, source),
        };
        out.push_str(&format!("{export}type {name}{generic_params} = {ts};\n\n"));
        return;
    }

    if let Type::Struct(fields) = &t.0 {
        generate_interface(
            out,
            name,
            &generic_params,
            fields,
            source,
            export,
            hierarchy,
        );
        return;
    }

    if let Type::Enum(variants) = &t.0 {
        let (discriminant, value) = enum_field_names(&t.1, source);
        generate_enum(out, name, variants, (discriminant, value), source, export);
        return;
    }

    if as_value_annotation(&t.1, source).is_some() {
        if let Some(values) = hierarchy.literal_values(&type_to_owned_type(&t.0, source)) {
            let elems = values.iter().map(owned_literal_to_ts).collect::<Vec<_>>();
            out.push_str(&format!(
                "{export}const {name} = [{}] as const;\n",
                elems.join(", ")
            ));
            if let Some(deprecated) = deprecated {
                push_jsdoc(out, &format_annotation(deprecated, source), "");
            }
            out.push_str(&format!(
                "{export}type {name} = (typeof {name})[number];\n\n"
            ));
            return;
        }
    }

    if let Type::Tuple(items) = &t.0 {
        if is_all_required_literals(items) {
            let values = items
                .iter()
                .map(|value| simple_type_to_ts(value, source))
                .collect::<Vec<_>>();
            out.push_str(&format!(
                "{export}const {name} = [{}] as const;\n",
                values.join(", ")
            ));
            if let Some(deprecated) = deprecated {
                push_jsdoc(out, &format_annotation(deprecated, source), "");
            }
            out.push_str(&format!("{export}type {name} = typeof {name};\n\n"));
            return;
        }
    }

    let ts = type_to_ts(&t.0, source);
    out.push_str(&format!("{export}type {name}{generic_params} = {ts};\n\n"));
}

// ── Interface (struct) generation ───────────────────────────────────

fn generate_interface(
    out: &mut String,
    name: &str,
    generic_params: &str,
    fields: &[KeyValExpr],
    source: &str,
    export: &str,
    hierarchy: &TypeHierarchy,
) {
    let dynamic = |value: &SimpleType| match value {
        SimpleType::Identifier(token, None) => hierarchy
            .generic_parameters(name)
            .unwrap_or_default()
            .iter()
            .any(|parameter| {
                parameter.name == token.text(source)
                    && parameter.constraint.as_deref().is_some_and(|bound| {
                        bound.starts_with('?')
                            || ts_type_is_optional(&OwnedType::named(bound), hierarchy)
                    })
            }),
        _ => false,
    };
    if fields.iter().any(|(_, value, _)| dynamic(value)) {
        out.push_str(&format!("{export}type {name}{generic_params} =\n"));
        for (index, (key, value, docs)) in fields.iter().enumerate() {
            let ty = simple_type_to_ts(value, source);
            let key = typescript_property_name(key.text(source));
            let doc = inline_jsdoc(docs.as_ref(), source);
            let part = if dynamic(value) {
                format!(
                    "(undefined extends {ty} ? {{ {doc}{key}?: {ty} }} : {{ {doc}{key}: {ty} }})"
                )
            } else {
                let opt = if ts_type_is_optional(&simple_to_owned_type(value, source), hierarchy) {
                    "?"
                } else {
                    ""
                };
                format!("{{ {doc}{key}{opt}: {ty} }}")
            };
            out.push_str(&format!(
                "  {}{part}{}\n",
                if index == 0 { "" } else { "& " },
                if index + 1 == fields.len() { ";" } else { "" }
            ));
        }
        out.push('\n');
        return;
    }
    out.push_str(&format!("{export}interface {name}{generic_params} {{\n"));
    for (key, value, docs) in fields {
        let ts_type = simple_type_to_ts(value, source);
        let optional = ts_type_is_optional(&simple_to_owned_type(value, source), hierarchy);

        if let Some(docs) = docs {
            push_jsdoc(out, &extract_documentation(docs, source), "  ");
        }
        let opt = if optional { "?" } else { "" };
        out.push_str(&format!(
            "  {}{opt}: {ts_type};\n",
            typescript_property_name(key.text(source))
        ));
    }
    out.push_str("}\n\n");
}

// ── Enum generation ─────────────────────────────────────────────────

fn generate_enum(
    out: &mut String,
    name: &str,
    variants: &[KeyValExpr],
    (discriminant, payload): (&str, &str),
    source: &str,
    export: &str,
) {
    let discriminant = typescript_property_name(discriminant);
    let payload = typescript_property_name(payload);
    let all_numeric = variants.iter().all(|(_, value, _)| match value {
        SimpleType::Literal(Literal::Float(_)) => true,
        SimpleType::Literal(Literal::Int(integer)) => !integer_uses_bigint(integer, source),
        _ => false,
    });

    if all_numeric {
        out.push_str(&format!("{export}enum {name} {{\n"));
        for (key, value, docs) in variants {
            if let Some(docs) = docs {
                push_jsdoc(out, &extract_documentation(docs, source), "  ");
            }
            out.push_str(&format!(
                "  {} = {},\n",
                typescript_property_name(key.text(source)),
                simple_type_to_ts(value, source)
            ));
        }
        out.push_str("}\n\n");
    } else {
        out.push_str(&format!("{export}type {name} =\n"));
        for (index, (key, value, docs)) in variants.iter().enumerate() {
            let payload_ts = simple_type_to_ts(value, source);
            if let Some(docs) = docs {
                push_jsdoc(out, &extract_documentation(docs, source), "  ");
            }
            let suffix = if index + 1 == variants.len() { ";" } else { "" };
            out.push_str(&format!(
                "  | {{ {discriminant}: \"{}\"; {payload}: {payload_ts} }}{suffix}\n",
                key.text(source)
            ));
        }
        out.push('\n');
    }
}

// ── AST → TypeScript string ─────────────────────────────────────────

fn type_to_ts(ty: &Type, source: &str) -> String {
    match ty {
        Type::Simple(simple) => optional_aware_ts(simple, source),
        Type::Tuple(items) => format!(
            "[{}]",
            items
                .iter()
                .map(|value| optional_aware_ts(value, source))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Type::Set(set) => format!("Set<{}>", simple_type_to_ts(&set.element_type, source)),
        Type::Struct(fields) => format!(
            "{{ {} }}",
            fields
                .iter()
                .map(|(key, value, docs)| format!(
                    "{}{}: {}",
                    inline_jsdoc(docs.as_ref(), source),
                    typescript_property_name(key.text(source)),
                    simple_type_to_ts(value, source)
                ))
                .collect::<Vec<_>>()
                .join("; ")
        ),
        Type::Enum(variants) => variants
            .iter()
            .map(|(key, value, docs)| {
                format!(
                    "{}{{ kind: \"{}\"; value: {} }}",
                    inline_jsdoc(docs.as_ref(), source),
                    key.text(source),
                    simple_type_to_ts(value, source)
                )
            })
            .collect::<Vec<_>>()
            .join(" | "),
        Type::Sum(items) => join_unique(
            items.iter().flat_map(|value| {
                let undefined = value.is_optional().then(|| "undefined".to_string());
                std::iter::once(simple_type_to_ts(value, source)).chain(undefined)
            }),
            " | ",
        ),
        Type::Intersection(items) => join_unique(
            items.iter().map(|value| simple_type_to_ts(value, source)),
            " & ",
        ),
    }
}

/// Distinct source types can map to the same TypeScript type (e.g. `u32` and `f64`).
fn join_unique(parts: impl Iterator<Item = String>, separator: &str) -> String {
    let mut unique: Vec<String> = Vec::new();
    for part in parts {
        if !unique.contains(&part) {
            unique.push(part);
        }
    }
    unique.join(separator)
}

/// Struct fields spell optionality with `?:`. Aliases, tuples, and unions have
/// no such marker, so it has to become an explicit `| undefined`.
fn optional_aware_ts(ty: &SimpleType, source: &str) -> String {
    match ty.is_optional() {
        true => format!("{} | undefined", simple_type_to_ts(ty, source)),
        false => simple_type_to_ts(ty, source),
    }
}

fn simple_type_to_ts(ty: &SimpleType, source: &str) -> String {
    match ty.inner() {
        SimpleType::Literal(literal) => literal_to_ts(literal, source),
        SimpleType::Identifier(identifier, arguments) => {
            named_type_to_ts(identifier.text(source), arguments.as_deref(), source)
        }
        SimpleType::Array(identifier, arguments) => {
            format!(
                "{}[]",
                named_type_to_ts(identifier.text(source), arguments.as_deref(), source)
            )
        }
        SimpleType::Optional(_) => unreachable!("inner() unwraps every optional layer"),
    }
}

fn named_type_to_ts(name: &str, arguments: Option<&[SimpleType]>, source: &str) -> String {
    if let (ty::DICT, Some([key, value])) = (name, arguments) {
        return format!(
            "Record<{}, {}>",
            simple_type_to_ts(key, source),
            optional_aware_ts(value, source)
        );
    }

    // Utilities are operations: TypeScript spells several of them differently.
    if let Some([target, ..]) = arguments {
        let optional = target.is_optional();
        let target = optional_aware_ts(target, source);
        match name {
            ty::KEYOF if optional => return format!("keyof ({target})"),
            ty::KEYOF => return format!("keyof {target}"),
            ty::REQUIRED => return format!("NonNullable<{target}>"),
            ty::COMPLETE => return format!("Required<{target}>"),
            _ => {}
        }
    }

    let base = match name {
        ty::PICK => "Pick",
        ty::OMIT => "Omit",
        ty::PARTIAL => "Partial",
        _ => native_type_to_ts(name).unwrap_or(name),
    };
    match arguments {
        None => base.to_string(),
        Some(arguments) => format!(
            "{base}<{}>",
            arguments
                .iter()
                .map(|value| optional_aware_ts(value, source))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

// ── Helpers ─────────────────────────────────────────────────────────

fn format_generic_params(
    generics: Option<&[(TokenData, Option<TokenData>)]>,
    source: &str,
) -> String {
    let Some(generics) = generics.filter(|generics| !generics.is_empty()) else {
        return String::new();
    };

    format!(
        "<{}>",
        generics
            .iter()
            .map(|(name, constraint)| {
                match constraint.map(|constraint| constraint.text(source)) {
                    Some(ty::KEY_TRAIT) => {
                        format!(
                            "{} extends string | number | bigint | symbol",
                            name.text(source)
                        )
                    }
                    _ => name.text(source).to_string(),
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    )
}

fn native_type_to_ts(name: &str) -> Option<&'static str> {
    Some(match name {
        ty::STRING
        | ty::CHAR
        | ty::UUID
        | ty::EMAIL
        | ty::URL
        | ty::HOSTNAME
        | ty::IP
        | ty::IPV4
        | ty::IPV6
        | ty::SEMVER
        | ty::DATE
        | ty::DATETIME
        | ty::DURATION
        | ty::XML
        | ty::YAML
        | ty::JSON
        | ty::TOML
        | ty::CSV
        | ty::TSV => "string",
        ty::BOOL => "boolean",
        ty::NUMBER
        | ty::I4
        | ty::I8
        | ty::I16
        | ty::I32
        | ty::U4
        | ty::U8
        | ty::U16
        | ty::U32
        | ty::F32
        | ty::F64
        | ty::DECIMAL => "number",
        ty::I64 | ty::I128 | ty::U64 | ty::U128 | ty::BIGINT | ty::INTEGER => "bigint",
        ty::BINARY => "Uint8Array",
        ty::FILE => "File",
        ty::FORM => "$TypedForm",
        ty::TAGGED => "$Tagged",
        ty::REGEX => "RegExp",
        ty::NEVER => "never",
        ty::ANY => "any",
        ty::NULL => "null",
        qualified::SYMBOL => "symbol",
        _ => return None,
    })
}

fn has_native_typescript_mapping(name: &str) -> bool {
    name == ty::DICT || native_type_to_ts(name).is_some()
}

fn literal_to_ts(lit: &Literal, source: &str) -> String {
    match lit {
        Literal::Int(integer) if integer_uses_bigint(integer, source) => {
            format!("{}n", integer.value)
        }
        Literal::Int(integer) => integer.value.to_string(),
        Literal::Float(float) => float.value.to_string(),
        Literal::String(s, _) => format!("\"{s}\""),
        Literal::Boolean(b, _) => b.to_string(),
    }
}

fn owned_literal_to_ts(literal: &OwnedLiteral) -> String {
    match literal {
        OwnedLiteral::Integer { value, cast, .. } if value_uses_bigint(value, cast.as_deref()) => {
            format!("{value}n")
        }
        OwnedLiteral::Integer { value, .. } => value.to_string(),
        OwnedLiteral::Float { value, .. } => value.to_string(),
        OwnedLiteral::String(value) => typescript_string_literal(value),
        OwnedLiteral::Boolean(value) => value.to_string(),
    }
}

fn integer_uses_bigint(integer: &IntLiteral, source: &str) -> bool {
    value_uses_bigint(&integer.value, integer.cast.map(|cast| cast.text(source)))
}

fn value_uses_bigint(value: &impl std::fmt::Display, cast: Option<&str>) -> bool {
    if cast.is_some_and(|cast| matches!(cast, ty::I64 | ty::I128 | ty::U64 | ty::U128 | ty::BIGINT))
    {
        return true;
    }

    value.to_string().parse::<i64>().map_or(true, |value| {
        !(-9_007_199_254_740_991..=9_007_199_254_740_991).contains(&value)
    })
}

fn format_annotation(annotation: &Annotation, source: &str) -> String {
    if annotation.ident.text(source) == ann::DEPRECATED {
        return match annotation.params.first() {
            Some(Expr::Type(Type::Simple(SimpleType::Literal(Literal::String(reason, _))))) => {
                format!("@deprecated {}", reason.replace("*/", "* /"))
            }
            _ => "@deprecated".to_string(),
        };
    }
    if annotation.params.is_empty() {
        format!("@{}", annotation.ident.text(source))
    } else {
        let arg_strs: Vec<String> = annotation
            .params
            .iter()
            .map(|value| expr_to_ts(value, source))
            .collect();
        format!(
            "@{}({})",
            annotation.ident.text(source),
            arg_strs.join(", ")
        )
    }
}

fn expr_to_ts(expr: &Expr, source: &str) -> String {
    match expr {
        Expr::Regex(token) => token.text(source).to_string(),
        Expr::Annotation(annotation) => format_annotation(annotation, source),
        Expr::Type(ty) => type_to_ts(ty, source),
    }
}

fn ts_type_is_optional(ty: &OwnedType, hierarchy: &TypeHierarchy) -> bool {
    hierarchy.is_assignable_to(&OwnedType::named(ty::NULL), ty)
        || matches!(ty, OwnedType::Optional(_))
}

fn is_all_required_literals(types: &[SimpleType]) -> bool {
    types.iter().all(|ty| matches!(ty, SimpleType::Literal(_)))
}

/// Names imported from other modules that the emitted local declarations reference.
fn referenced_type_names<'a>(ast: &[Declaration], source: &'a str) -> HashSet<&'a str> {
    fn simple<'a>(ty: &SimpleType, source: &'a str, names: &mut HashSet<&'a str>) {
        match ty {
            SimpleType::Literal(_) => {}
            SimpleType::Optional(inner) => simple(inner, source, names),
            SimpleType::Identifier(token, arguments) | SimpleType::Array(token, arguments) => {
                names.insert(token.text(source));
                for argument in arguments.iter().flatten() {
                    simple(argument, source, names);
                }
            }
        }
    }
    fn complex<'a>(ty: &Type, source: &'a str, names: &mut HashSet<&'a str>) {
        match ty {
            Type::Simple(ty) => simple(ty, source, names),
            Type::Tuple(items) | Type::Sum(items) | Type::Intersection(items) => {
                for item in items {
                    simple(item, source, names);
                }
            }
            Type::Set(set) => simple(&set.element_type, source, names),
            Type::Struct(fields) | Type::Enum(fields) => {
                for (_, value, _) in fields {
                    simple(value, source, names);
                }
            }
        }
    }

    let mut names = HashSet::new();
    for decl in ast {
        if let Declaration::Type { ty, .. } = decl {
            match use_type_override(&ty.1, NAMESPACE, source) {
                Some(Expr::Type(override_type)) => complex(override_type, source, &mut names),
                _ => complex(&ty.0, source, &mut names),
            }
        }
    }
    names
}

/// Re-export specifiers for a declaration generated in another module, flagged
/// `true` when type-only. Enums, `@TS::as_value` sums and literal tuples are runtime values.
fn reexport_specifiers(name: &str, definition: &TypeDefinition) -> Vec<(String, bool)> {
    let numeric = |ty: &OwnedType| match ty {
        OwnedType::Literal(OwnedLiteral::Float { .. }) => true,
        OwnedType::Literal(OwnedLiteral::Integer { value, cast, .. }) => {
            !value_uses_bigint(value, cast.as_deref())
        }
        _ => false,
    };
    let constant = || vec![(name.to_string(), false)];
    if definition.use_type(NAMESPACE).is_some() {
        return vec![(name.to_string(), true)];
    }
    if definition
        .annotations
        .iter()
        .any(|annotation| annotation.name == AS_VALUE_ANNOTATION)
    {
        return constant();
    }
    match &definition.body {
        Some(OwnedType::Enum(variants)) if variants.iter().all(|variant| numeric(&variant.ty)) => {
            vec![(name.to_string(), false)]
        }
        Some(OwnedType::Tuple(items))
            if items
                .iter()
                .all(|item| matches!(item, OwnedType::Literal(_))) =>
        {
            constant()
        }
        _ => vec![(name.to_string(), true)],
    }
}

fn push_jsdoc(out: &mut String, docs: &str, indent: &str) {
    out.push_str(&format_jsdoc(docs, indent));
}

fn format_jsdoc(docs: &str, indent: &str) -> String {
    let mut result = format!("{indent}/**\n");
    for line in docs.lines() {
        result.push_str(&format!("{indent} * {line}\n"));
    }
    result.push_str(&format!("{indent} */\n"));
    result
}

fn inline_jsdoc(docs: Option<&xenomorph_common::TokenData>, source: &str) -> String {
    docs.map(|docs| {
        format!(
            "/** {} */ ",
            extract_documentation(docs, source)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        )
    })
    .unwrap_or_default()
}

fn ts_import_specifier(from_module_path: &str, to_module_path: &str) -> String {
    relative_module_path(from_module_path, to_module_path)
}

fn typescript_property_name(wire_name: &str) -> String {
    if is_typescript_identifier_name(wire_name) {
        wire_name.to_string()
    } else {
        typescript_string_literal(wire_name)
    }
}

fn is_typescript_identifier_name(candidate: &str) -> bool {
    let mut characters = candidate.chars();
    let Some(first) = characters.next() else {
        return false;
    };
    (first == '_' || first == '$' || first.is_alphabetic())
        && characters
            .all(|character| character == '_' || character == '$' || character.is_alphanumeric())
}

fn typescript_string_literal(value: &str) -> String {
    let mut output = String::from("\"");
    for character in value.chars() {
        match character {
            '\\' => output.push_str("\\\\"),
            '"' => output.push_str("\\\""),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            control if control.is_control() => {
                output.push_str(&format!("\\u{:04X}", control as u32));
            }
            character => output.push(character),
        }
    }
    output.push('"');
    output
}

fn is_typescript_keyword(candidate: &str) -> bool {
    matches!(
        candidate,
        "break"
            | "case"
            | "catch"
            | "class"
            | "const"
            | "continue"
            | "debugger"
            | "default"
            | "delete"
            | "do"
            | "else"
            | "enum"
            | "export"
            | "extends"
            | "false"
            | "finally"
            | "for"
            | "function"
            | "if"
            | "import"
            | "in"
            | "instanceof"
            | "new"
            | "null"
            | "return"
            | "super"
            | "switch"
            | "this"
            | "throw"
            | "true"
            | "try"
            | "typeof"
            | "var"
            | "void"
            | "while"
            | "with"
            | "as"
            | "implements"
            | "interface"
            | "let"
            | "package"
            | "private"
            | "protected"
            | "public"
            | "static"
            | "yield"
            | "any"
            | "boolean"
            | "constructor"
            | "declare"
            | "get"
            | "infer"
            | "is"
            | "keyof"
            | "module"
            | "namespace"
            | "never"
            | "readonly"
            | "require"
            | "number"
            | "object"
            | "set"
            | "string"
            | "symbol"
            | "type"
            | "undefined"
            | "unique"
            | "unknown"
            | "from"
            | "of"
            | "override"
            | "satisfies"
    )
}

fn report_typescript_keyword(
    identifier: &TokenData,
    kind: &str,
    errors: &mut Vec<XenoDiagnostic>,
    source: &str,
) {
    if is_typescript_keyword(identifier.text(source)) {
        errors.push(XenoDiagnostic {
            tags: vec![],
            location: *identifier,
            message: format!(
                "TypeScript {kind} identifier '{}' conflicts with a reserved keyword.",
                identifier.text(source)
            ),
            severity: XenoDiagSeverity::Err,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const FIXTURE_SOURCE: &str = "displayName string /** Name shown to users. */ T HasLength U value match /^[A-Z]+$/ Dict symbol u64 Marker Alias K KeyTrait 9007199254740991 9007199254740992 1.234567890123456789 1.25 decimal ecu.test class type set \"a\" \"b\" ] >";
    use xenomorph_common::parser::{
        FloatLiteral,
        FloatRepresentation,
        IntegerRepresentation,
        IntegerSize,
        SetType,
    };
    use xenomorph_common::semantic::{
        OwnedType,
        TypeDeclarationInfo,
        TypeHierarchy,
        BUILTIN_TYPES,
    };

    fn fixture_generator() -> TsGenerator {
        let mut g = TsGenerator::new();
        g.set_source(FIXTURE_SOURCE);
        g
    }

    /// Validate generated declarations when the extension's compiler is installed.
    fn assert_typescript(output: &str, assertions: &str) {
        use std::io::Write;
        use std::process::{
            Command,
            Stdio,
        };

        let compiler = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../extensions/vscode/client/node_modules/typescript/lib/typescript.js");
        if !compiler.is_file() {
            eprintln!("Skipping TypeScript compilation: install the VS Code client dependencies.");
            return;
        }
        let mut child = Command::new("node")
            .args([
                "-e",
                r#"
const ts = require(process.argv[1]);
const source = require('fs').readFileSync(0, 'utf8');
const name = '__xeno_generated_regression__.ts';
const options = { strict: true, noEmit: true, target: ts.ScriptTarget.ES2020 };
const host = ts.createCompilerHost(options);
const original = host.getSourceFile.bind(host);
host.getSourceFile = (file, ...args) => file.endsWith(name)
    ? ts.createSourceFile(file, source, options.target, true)
    : original(file, ...args);
const program = ts.createProgram([name], options, host);
const diagnostics = ts.getPreEmitDiagnostics(program);
if (diagnostics.length) {
    console.error(ts.formatDiagnosticsWithColorAndContext(diagnostics, host));
    process.exit(1);
}
"#,
            ])
            .arg(compiler)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("Node.js is required when the TypeScript compiler is installed");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(format!("{output}\n{assertions}").as_bytes())
            .unwrap();
        let result = child.wait_with_output().unwrap();
        assert!(
            result.status.success(),
            "{}\n{output}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    #[test]
    fn forms_use_a_shared_tag_unless_the_container_is_generic() {
        use xenomorph_common::lexer::Lexer;
        use xenomorph_common::parser::Parser;
        let source = "pub type Body = form<string>; pub type Upload = file;";
        let tokens = Lexer::tokenize(source).unwrap();
        let (ast, diagnostics) = Parser::parse(&tokens, source);
        assert!(diagnostics.is_empty());
        let mut generator = TsGenerator::new();
        generator.module_path = "api/request".into();
        generator.set_source(source);
        generator.on_before_ast(&ast, &mut vec![]);
        let import = "import type { Tagged as $Tagged } from \"../$xeno-tags\";";
        assert!(generator.out.contains(import), "{}", generator.out);
        assert!(generator.out.contains("$Tagged<FormData, T>"));
        assert!(generator.out.contains("$TypedForm<string>"));
        assert!(generator.out.contains("Upload = File;"));
        assert_typescript(
            &generator
                .out
                .replace(import, &TAG_SOURCE.replace("Tagged", "$Tagged")),
            "declare const body: Body; const base: FormData = body;
             // @ts-expect-error a plain form lacks the tag
             const raw: Body = new FormData();
             // @ts-expect-error a different payload is not interchangeable
             const wrong: $TypedForm<boolean> = body;",
        );
        let mut config = Config::default();
        config.plugins.config.insert(
            "typescript".into(),
            "{ form_type = 'App.Form', form_generic = true }"
                .parse::<ConfigValue>()
                .unwrap(),
        );
        let mut generator = configured_generator(&config);
        generator.set_source(source);
        generator.on_before_ast(&ast, &mut vec![]);
        assert!(generator.out.contains("type $TypedForm<T> = App.Form<T>;"));
        assert!(!generator.needs_tags);
    }

    #[test]
    fn defaults_do_not_change_types_in_a_target_without_defaulting() {
        use xenomorph_common::lexer::Lexer;
        use xenomorph_common::parser::Parser;
        let source = concat!(
            "pub type DefaultFalse = bool @default(false); ",
            "pub type OptionalFalse = ?bool @default(false); ",
            "pub type A = ?bool @default(true); ",
            "pub type Missing = ?bool @defaultIfMissing(true); ",
            "pub type Present = bool @defaultIfMissing(false); ",
            "type Copy = DefaultFalse; ",
            "type Flags = { enabled: Copy, other: OptionalFalse, required: bool }; ",
            "type CsvOptionsOf<Enabled: ?bool> = { csv_enable: Enabled }; ",
            "type OptBool = ?bool; ",
            "type AliasOptionsOf<Enabled: OptBool> = { csv_enable: Enabled }; ",
            "type CsvOptions = CsvOptionsOf<DefaultFalse>;",
        );
        let tokens = Lexer::tokenize(source).unwrap();
        let (ast, diagnostics) = Parser::parse(&tokens, source);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let mut generator = TsGenerator::new();
        generator.set_source(source);
        generator.type_hierarchy.set_current_module("test");
        generator.type_hierarchy.register_module("test", vec![]);
        for builtin in BUILTIN_TYPES {
            generator.type_hierarchy.insert_semantic_type(builtin);
        }
        for declaration in &ast {
            if let Declaration::Type {
                name, generics, ty, ..
            } = declaration
            {
                generator.type_hierarchy.insert_declaration(
                    "test",
                    name.text(source),
                    TypeDeclarationInfo::from_ast(generics.as_deref(), &ty.0, source),
                );
                generator.type_hierarchy.set_declaration_annotations(
                    "test",
                    name.text(source),
                    xenomorph_common::semantic::declaration_annotations(&ty.1, source),
                );
            }
        }
        generator.on_before_ast(&ast, &mut vec![]);
        let output = &generator.out;
        assert!(
            output.contains("export type DefaultFalse = boolean;"),
            "{output}"
        );
        assert!(
            output.contains("export type OptionalFalse = boolean | undefined;"),
            "{output}"
        );
        assert!(
            output.contains("export type A = boolean | undefined;"),
            "{output}"
        );
        assert!(output.contains("  enabled: Copy;"), "{output}");
        assert!(output.contains("  other?: OptionalFalse;"), "{output}");
        assert!(output.contains("  required: boolean;"), "{output}");
        assert!(
            output.contains(
                "(undefined extends Enabled ? { csv_enable?: Enabled } : { csv_enable: Enabled })"
            ),
            "{output}"
        );
        assert_typescript(
            output,
            r#"
const optional: A = undefined;
const missingOptional: Missing = undefined;
const missingOmitted: CsvOptionsOf<Missing> = {};
const omitted: CsvOptionsOf<OptionalFalse> = {};
const aliasOmitted: AliasOptionsOf<OptionalFalse> = {};
const present: CsvOptions = { csv_enable: true };
// @ts-expect-error a nonoptional argument still requires the field
const missing: CsvOptions = {};
// @ts-expect-error default metadata alone does not make the type optional
const missingDefault: DefaultFalse = undefined;
// @ts-expect-error defaultIfMissing preserves required types too
const missingPresent: Present = undefined;
"#,
        );
    }
    #[test]
    fn reexports_keep_runtime_values_and_imports_only_referenced_types() {
        use xenomorph_common::lexer::Lexer;
        use xenomorph_common::parser::Parser;

        let other = concat!(
            "pub type Kind = enum { A: 1, B: 2 }; ",
            "pub type Big = enum { A: 1 as u64 }; ",
            "pub type Colors = | \"red\" @TS::as_value; ",
            "pub type Pair = [1, 2]; ",
            "pub type Text = string; ",
            "pub type Used = bool;",
        );
        let source = concat!(
            "pub import other::{Kind, Big, Colors, Pair, Text}; ",
            "import other::{Used}; ",
            "pub type Root = { used: ?Used };",
        );
        let names = ["Kind", "Big", "Colors", "Pair", "Text", "Used"];
        let mut generator = TsGenerator::new();
        generator.set_source(source);
        generator.module_path = "index".into();
        generator.imported_types = HashMap::from([(
            "other".to_string(),
            names.iter().map(|name| name.to_string()).collect(),
        )]);
        let hierarchy = &mut generator.type_hierarchy;
        hierarchy.set_current_module("index");
        hierarchy.register_bindings(
            "index".into(),
            HashMap::from([(
                "other".to_string(),
                names.iter().map(|name| name.to_string()).collect(),
            )]),
        );
        let tokens = Lexer::tokenize(other).unwrap();
        let (other_ast, diagnostics) = Parser::parse(&tokens, other);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        for declaration in &other_ast {
            if let Declaration::Type {
                name, generics, ty, ..
            } = declaration
            {
                hierarchy.insert_declaration(
                    "other",
                    name.text(other),
                    TypeDeclarationInfo::from_ast(generics.as_deref(), &ty.0, other),
                );
                hierarchy.set_declaration_annotations(
                    "other",
                    name.text(other),
                    xenomorph_common::semantic::declaration_annotations(&ty.1, other),
                );
            }
        }

        let tokens = Lexer::tokenize(source).unwrap();
        let (ast, diagnostics) = Parser::parse(&tokens, source);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        generator.on_before_ast(&ast, &mut Vec::new());
        let output = &generator.out;

        assert!(
            output.contains("import type { Used } from \"./other\";\n"),
            "{output}"
        );
        assert!(
            output.contains(concat!(
                "export { Kind, type Big, Colors, ",
                "Pair, type Text } from \"./other\";\n"
            )),
            "{output}"
        );
        assert!(!output.contains("export type { Kind"), "{output}");
    }

    #[test]
    fn enum_annotations_rename_the_tagged_union_fields() {
        use xenomorph_common::lexer::Lexer;
        use xenomorph_common::parser::Parser;

        let source = concat!(
            "pub type Named = enum { A: string, B: bool } ",
            "@TS::enum_discriminant(\"type\") @TS::enum_value(\"data\"); ",
            "pub type Default = enum { A: string };",
        );
        let tokens = Lexer::tokenize(source).unwrap();
        let (ast, diagnostics) = Parser::parse(&tokens, source);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let mut generator = TsGenerator::new();
        generator.set_source(source);
        generator.on_before_ast(&ast, &mut Vec::new());
        let output = &generator.out;

        assert!(
            output.contains(concat!(
                "export type Named =\n",
                "  | { type: \"A\"; data: string }\n",
                "  | { type: \"B\"; data: boolean };\n"
            )),
            "{output}"
        );
        assert!(
            output.contains("export type Default =\n  | { kind: \"A\"; value: string };\n"),
            "{output}"
        );
    }

    #[test]
    fn enum_discriminant_and_value_fields_must_differ() {
        for source in [
            "type T = enum { A: string } @TS::enum_discriminant(\"value\");",
            "type T = enum { A: string } @TS::enum_value(\"kind\");",
        ] {
            let errors = ts_analyzer_errors(source);
            assert_eq!(errors.len(), 1, "{source}: {errors:#?}");
            assert!(errors[0].message.contains("must differ"), "{errors:#?}");
        }
        assert!(
            ts_analyzer_errors("type T = enum { A: string } @TS::enum_value(\"data\");").is_empty()
        );
    }

    #[test]
    fn enum_discriminant_and_value_set_to_the_same_name_are_rejected() {
        let source = concat!(
            "type T = enum { A: string } ",
            "@TS::enum_discriminant(\"kill_the_wabbit\") ",
            "@TS::enum_value(\"kill_the_wabbit\");",
        );
        let errors = ts_analyzer_errors(source);
        assert_eq!(errors.len(), 1, "{errors:#?}");
        assert!(
            errors[0].message.contains("both are 'kill_the_wabbit'"),
            "{errors:#?}"
        );
        assert_eq!(errors[0].location.text(source), "TS::enum_value");
    }

    fn ts_analyzer_errors(source: &str) -> Vec<XenoDiagnostic> {
        use xenomorph_common::lexer::Lexer;
        use xenomorph_common::parser::Parser;

        let tokens = Lexer::tokenize(source).unwrap();
        let (ast, diagnostics) = Parser::parse(&tokens, source);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let Declaration::Type { ty, .. } = &ast[0] else {
            panic!("expected a type declaration");
        };
        let mut analyzer = TsAnalyzer::default();
        analyzer.set_source(source);
        let mut errors = Vec::new();
        analyzer.on_before_type(ty, &mut errors);
        errors
    }

    #[test]
    fn deprecated_marks_each_generated_declaration_with_jsdoc() {
        use xenomorph_common::lexer::Lexer;
        use xenomorph_common::parser::Parser;

        let source = concat!(
            "/** Use Current instead. */ pub type OldText = string @deprecated; ",
            "pub type OldRecord = { value: OldText } @deprecated; ",
            "pub type OldEnum = enum { Yes: 1, No: 0 } @deprecated; ",
            "pub type OldGeneric<T> = T @deprecated; ",
            "pub type OldColors = |\"red\" | \"green\" @TS::as_value @deprecated; ",
            "pub type OldTuple = [1, 2] @deprecated; ",
            "pub type Current = OldText;",
        );
        let tokens = Lexer::tokenize(source).unwrap();
        let (ast, diagnostics) = Parser::parse(&tokens, source);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let mut generator = TsGenerator::new();
        generator.set_source(source);
        generator.on_before_ast(&ast, &mut Vec::new());
        let output = &generator.out;

        assert!(output.contains(" * Use Current instead."));
        for declaration in [
            "export type OldText =",
            "export interface OldRecord {",
            "export enum OldEnum {",
            "export type OldGeneric<T> =",
            "export const OldColors =",
            "export type OldColors =",
            "export const OldTuple =",
            "export type OldTuple =",
        ] {
            assert!(
                output.contains(&format!(" * @deprecated\n */\n{declaration}")),
                "{output}"
            );
        }
        assert_eq!(output.matches("@deprecated").count(), 8);
        assert!(output.contains("export type Current = OldText;"));
        assert!(!output.contains(" */\nexport type Current"));
    }

    #[test]
    fn deprecated_reasons_are_jsdoc_text_on_both_constants_and_aliases() {
        use xenomorph_common::lexer::Lexer;
        use xenomorph_common::parser::Parser;

        let source = "pub type Old = | \"red\" @TS::as_value @deprecated(\"Use NewType.\nKeep */ inside documentation.\");";
        let tokens = Lexer::tokenize(source).unwrap();
        let (ast, diagnostics) = Parser::parse(&tokens, source);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let mut generator = TsGenerator::new();
        generator.set_source(source);
        generator.on_before_ast(&ast, &mut Vec::new());
        let output = &generator.out;

        assert_eq!(
            output
                .matches(
                    " * @deprecated Use NewType.\n * Keep * / inside documentation.\n */\nexport "
                )
                .count(),
            2
        );
        assert!(!output.contains("@deprecated("));
    }

    #[test]
    fn test_type_and_field_docs_are_preserved() {
        let key = xenomorph_common::TokenData::new(0, 11);
        let field_type = xenomorph_common::TokenData::new(12, 18);
        let field_docs = xenomorph_common::TokenData::new(19, 46);
        let ty = (
            Type::Struct(vec![(
                key,
                SimpleType::Identifier(field_type, None),
                Some(field_docs),
            )]),
            vec![],
        );
        let mut out = String::new();

        generate_type_decl(
            &mut out,
            &Some("A user-facing profile.".to_string()),
            "Profile",
            None,
            &ty,
            FIXTURE_SOURCE,
            true,
        );

        assert!(out.contains(" * A user-facing profile."));
        assert!(out.contains("   * Name shown to users."));
        assert!(out.contains("  displayName: string;"));
    }

    #[test]
    fn unions_dedupe_members_that_map_to_the_same_typescript_type() {
        use xenomorph_common::lexer::Lexer;
        use xenomorph_common::parser::Parser;
        let source = "type A = |string|u32|f64|bool; type B = |?u32|?f64|string;";
        let tokens = Lexer::tokenize(source).unwrap();
        let (ast, diagnostics) = Parser::parse(&tokens, source);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let rendered = ast
            .iter()
            .filter_map(|declaration| match declaration {
                Declaration::Type { ty, .. } => Some(type_to_ts(&ty.0, source)),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            rendered,
            ["string | number | boolean", "number | undefined | string"]
        );
    }

    #[test]
    fn optional_generic_arguments_keep_their_optionality() {
        use xenomorph_common::lexer::Lexer;
        use xenomorph_common::parser::Parser;
        let source = "type A = Arr<?T>; type B = Dict<string, ?T>; type C = Keyof<?T>;";
        let tokens = Lexer::tokenize(source).unwrap();
        let (ast, diagnostics) = Parser::parse(&tokens, source);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let rendered = ast
            .iter()
            .filter_map(|declaration| match declaration {
                Declaration::Type { ty, .. } => Some(type_to_ts(&ty.0, source)),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            rendered,
            [
                "Arr<T | undefined>",
                "Record<string, T | undefined>",
                "keyof (T | undefined)",
            ]
        );
    }

    #[test]
    fn test_type_alias_includes_generic_parameters() {
        let type_parameter = xenomorph_common::TokenData::new(47, 48);
        let constraint = xenomorph_common::TokenData::new(49, 58);
        let aliased_type = xenomorph_common::TokenData::new(47, 48);
        let generics = [(type_parameter, Some(constraint))];
        let ty = (
            Type::Simple(SimpleType::Identifier(aliased_type, None)),
            vec![],
        );
        let mut out = String::new();

        generate_type_decl(
            &mut out,
            &None,
            "UserName",
            Some(&generics),
            &ty,
            FIXTURE_SOURCE,
            true,
        );

        assert_eq!(out, "export type UserName<T> = T;\n\n");
    }

    #[test]
    fn test_interface_includes_multiple_generic_parameters() {
        let first_parameter = xenomorph_common::TokenData::new(47, 48);
        let second_parameter = xenomorph_common::TokenData::new(59, 60);
        let field_name = xenomorph_common::TokenData::new(61, 66);
        let field_type = xenomorph_common::TokenData::new(47, 48);
        let generics = [(first_parameter, None), (second_parameter, None)];
        let ty = (
            Type::Struct(vec![(
                field_name,
                SimpleType::Identifier(field_type, None),
                None,
            )]),
            vec![],
        );
        let mut out = String::new();

        generate_type_decl(
            &mut out,
            &None,
            "Container",
            Some(&generics),
            &ty,
            FIXTURE_SOURCE,
            true,
        );

        assert_eq!(
            out,
            "export interface Container<T, U> {\n  value: T;\n}\n\n"
        );
    }

    #[test]
    fn punctuation_in_wire_property_names_is_quoted() {
        let key = token("ecu.test");
        let field_type = token("string");
        let ty = (
            Type::Struct(vec![(key, SimpleType::Identifier(field_type, None), None)]),
            vec![],
        );
        let mut out = String::new();

        generate_type_decl(&mut out, &None, "Payload", None, &ty, FIXTURE_SOURCE, true);

        assert!(out.contains("  \"ecu.test\": string;"));
    }

    #[test]
    fn typescript_keywords_are_rejected_for_native_declaration_names() {
        let name = token("class");
        let from = token("type");
        let value = token("string");
        let declaration = Declaration::Type {
            public: None,
            docs: None,
            name,
            generics: None,
            ty: (Type::Simple(SimpleType::Identifier(value, None)), vec![]),
            from,
            to: value,
        };
        let mut errors = Vec::new();

        fixture_generator().on_before_decl(&declaration, &mut errors);

        assert_eq!(errors.len(), 1);
        assert_eq!(
            errors[0].message,
            "TypeScript type identifier 'class' conflicts with a reserved keyword."
        );
    }

    #[test]
    fn test_match_annotation_is_preserved_in_jsdoc() {
        let string_type = xenomorph_common::TokenData::new(12, 18);
        let match_name = xenomorph_common::TokenData::new(67, 72);
        let regex = xenomorph_common::TokenData::new(73, 83);
        let ty = (
            Type::Simple(SimpleType::Identifier(string_type, None)),
            vec![Annotation {
                ident: match_name,
                params: vec![Expr::Regex(regex)],
            }],
        );
        let mut out = String::new();

        generate_type_decl(
            &mut out,
            &None,
            "Uppercase",
            None,
            &ty,
            FIXTURE_SOURCE,
            true,
        );

        assert_eq!(
            out,
            "/**\n * @match(/^[A-Z]+$/)\n */\nexport type Uppercase = string;\n\n"
        );
    }

    fn token(value: &str) -> TokenData {
        let start = FIXTURE_SOURCE.find(value).unwrap();
        TokenData::new(start, start + value.len())
    }

    fn module_generator(source: &str) -> (TsGenerator, Vec<Declaration>) {
        use xenomorph_common::lexer::Lexer;
        use xenomorph_common::parser::Parser;

        let tokens = Lexer::tokenize(source).unwrap();
        let (ast, diagnostics) = Parser::parse(&tokens, source);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let mut generator = TsGenerator::new();
        generator.set_source(source);
        generator.type_hierarchy.set_current_module("test");
        generator.type_hierarchy.register_module("test", vec![]);
        for builtin in BUILTIN_TYPES {
            generator.type_hierarchy.insert_semantic_type(builtin);
        }
        for declaration in &ast {
            if let Declaration::Type {
                name, generics, ty, ..
            } = declaration
            {
                generator.type_hierarchy.insert_declaration(
                    "test",
                    name.text(source),
                    TypeDeclarationInfo::from_ast(generics.as_deref(), &ty.0, source),
                );
                generator.type_hierarchy.set_declaration_annotations(
                    "test",
                    name.text(source),
                    xenomorph_common::semantic::declaration_annotations(&ty.1, source),
                );
            }
        }
        (generator, ast)
    }

    #[test]
    fn as_value_sums_emit_ordered_unique_constants() {
        let source = concat!(
            "pub type VttReleaseTypeName = | \"RT8\" | \"RT6_2\" | \"Dev\" @TS::as_value; ",
            "pub type CriterionReleaseType = | VttReleaseTypeName | \"Common\" | \"RT8\" @TS::as_value; ",
            "pub type Mixed = | 2 | true | 2 @TS::as_value; ",
            "pub type Plain = | \"a\" | \"b\";",
        );
        let (mut generator, ast) = module_generator(source);
        generator.on_before_ast(&ast, &mut Vec::new());
        let output = &generator.out;

        for expected in [
            "export const VttReleaseTypeName = [\"RT8\", \"RT6_2\", \"Dev\"] as const;\n",
            "export type VttReleaseTypeName = (typeof VttReleaseTypeName)[number];\n",
            "export const CriterionReleaseType = [\"RT8\", \"RT6_2\", \"Dev\", \"Common\"] as const;\n",
            "export type CriterionReleaseType = (typeof CriterionReleaseType)[number];\n",
            "export const Mixed = [2, true] as const;\n",
            "export type Plain = \"a\" | \"b\";\n",
        ] {
            assert!(output.contains(expected), "{expected}\n{output}");
        }
        assert_typescript(
            output,
            r#"
const release: CriterionReleaseType = "Common";
// @ts-expect-error only declared values are members
const unknown: CriterionReleaseType = "Other";
"#,
        );
    }

    #[test]
    fn as_value_requires_a_literal_sum() {
        let source =
            "type A = | \"a\" | string @TS::as_value; type B = | \"a\" | \"b\" @TS::as_value;";
        let (generator, ast) = module_generator(source);
        let mut analyzer = TsAnalyzer::default();
        analyzer.set_source(source);
        analyzer.type_hierarchy = generator.type_hierarchy;
        let mut errors = Vec::new();
        for declaration in &ast {
            if let Declaration::Type { ty, .. } = declaration {
                analyzer.on_before_type(ty, &mut errors);
            }
        }
        assert_eq!(errors.len(), 1, "{errors:#?}");
        assert!(
            errors[0]
                .message
                .starts_with("@TS::as_value requires a sum of literals"),
            "{errors:#?}"
        );
        assert_eq!(errors[0].location.text(source), "TS::as_value");
    }

    #[test]
    fn sets_stay_collection_types() {
        let keyword = token("set");
        let element = token("string");
        let closing = token(">");
        let ty = (
            Type::Set(SetType {
                keyword,
                element_type: SimpleType::Identifier(element, None),
                last_token: closing,
            }),
            vec![],
        );
        let mut out = String::new();

        generate_type_decl(&mut out, &None, "A", None, &ty, FIXTURE_SOURCE, true);

        assert_eq!(out, "export type A = Set<string>;\n\n");
    }

    #[test]
    fn literal_tuples_emit_a_value_constant_and_keep_their_tuple_type() {
        let first = token("\"a\"");
        let second = token("\"b\"");
        let ty = (
            Type::Tuple(vec![
                SimpleType::Literal(Literal::String("a".to_string(), first)),
                SimpleType::Literal(Literal::String("b".to_string(), second)),
            ]),
            vec![],
        );
        let mut out = String::new();

        generate_type_decl(&mut out, &None, "P", None, &ty, FIXTURE_SOURCE, true);

        assert_eq!(
            out,
            "export const P = [\"a\", \"b\"] as const;\nexport type P = typeof P;\n\n"
        );
    }

    #[test]
    fn files_use_native_file_in_aliases_fields_arrays_and_generics() {
        use xenomorph_common::lexer::Lexer;
        use xenomorph_common::parser::Parser;
        let source = concat!(
            "pub type Upload = file; ",
            "pub type Uploads = file[]; ",
            "pub type Box<T> = { value: T }; ",
            "pub type Request = { upload: file, optional: ?file, uploads: file[], boxed: Box<file> };",
        );
        let tokens = Lexer::tokenize(source).unwrap();
        let (ast, diagnostics) = Parser::parse(&tokens, source);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let mut generator = TsGenerator::new();
        generator.set_source(source);
        for builtin in BUILTIN_TYPES {
            generator.type_hierarchy.insert_semantic_type(builtin);
        }
        let mut errors = Vec::new();
        generator.on_before_ast(&ast, &mut errors);
        generator.on_simple_type(
            &SimpleType::Identifier(TokenData::new(18, 22), None),
            &mut errors,
        );
        assert!(errors.is_empty(), "{errors:#?}");
        let output = &generator.out;
        assert!(output.contains("export type Upload = File;"), "{output}");
        assert!(output.contains("export type Uploads = File[];"), "{output}");
        assert!(output.contains("  upload: File;"), "{output}");
        assert!(output.contains("  optional?: File;"), "{output}");
        assert!(output.contains("  uploads: File[];"), "{output}");
        assert!(output.contains("  boxed: Box<File>;"), "{output}");
        assert_typescript(output, "declare const upload: File; const request: Request = { upload, uploads: [upload], boxed: { value: upload } };");
    }

    #[test]
    fn test_builtin_mappings() {
        assert_eq!(native_type_to_ts("string"), Some("string"));
        assert_eq!(native_type_to_ts("bool"), Some("boolean"));
        assert_eq!(native_type_to_ts("u8"), Some("number"));
        assert_eq!(native_type_to_ts("u64"), Some("bigint"));
        assert_eq!(native_type_to_ts("bigint"), Some("bigint"));
        assert_eq!(native_type_to_ts("binary"), Some("Uint8Array"));
        assert_eq!(native_type_to_ts("file"), Some("File"));
        assert_eq!(native_type_to_ts("json"), Some("string"));
        assert_eq!(native_type_to_ts("null"), Some("null"));
        assert_eq!(native_type_to_ts("NEVER"), Some("never"));
        assert_eq!(native_type_to_ts("symbol"), None);
        assert_eq!(native_type_to_ts("TS::symbol"), Some("symbol"));
        assert_eq!(native_type_to_ts("Dict"), None);
        assert!(has_native_typescript_mapping("Dict"));
        assert!(!has_native_typescript_mapping("dict"));
        assert_eq!(native_type_to_ts("MyCustomType"), None);
    }

    #[test]
    fn symbol_is_a_dictionary_key_and_maps_to_the_ts_primitive() {
        assert!(SYMBOL.implements(&KEY_TRAIT));

        let mut hierarchy = TypeHierarchy::default();
        for semantic_type in BUILTIN_TYPES {
            hierarchy.insert_semantic_type(semantic_type);
        }
        hierarchy.insert_semantic_type(&SYMBOL);
        assert!(hierarchy.get_type("symbol").is_some());
        assert!(hierarchy
            .get_type("symbol")
            .is_some_and(|definition| definition
                .traits
                .iter()
                .any(|candidate| candidate == "KeyTrait")));
        let key_parameter = hierarchy
            .generic_parameters("Dict")
            .and_then(|parameters| parameters.into_iter().next())
            .expect("Dict should have a key parameter");
        assert_eq!(key_parameter.constraint.as_deref(), Some("KeyTrait"));
        assert!(hierarchy.satisfies_constraint(
            &OwnedType::named("symbol"),
            key_parameter
                .constraint
                .as_deref()
                .expect("Dict keys should be constrained"),
            key_parameter.constraint_scope.as_deref(),
        ));

        let dict = TokenData::new(84, 88);
        let symbol = TokenData::new(89, 95);
        let value = TokenData::new(12, 18);
        let ty = SimpleType::Identifier(
            dict,
            Some(vec![
                SimpleType::Identifier(symbol, None),
                SimpleType::Identifier(value, None),
            ]),
        );

        assert_eq!(
            simple_type_to_ts(&ty, FIXTURE_SOURCE),
            "Record<symbol, string>"
        );

        let wide_integer = TokenData::new(96, 99);
        let wide_integer_dict = SimpleType::Identifier(
            dict,
            Some(vec![
                SimpleType::Identifier(wide_integer, None),
                SimpleType::Identifier(value, None),
            ]),
        );
        assert_eq!(
            simple_type_to_ts(&wide_integer_dict, FIXTURE_SOURCE),
            "Record<bigint, string>"
        );
    }

    #[test]
    fn typescript_reports_static_types_without_an_explicit_mapping() {
        static MARKER: SemanticType = SemanticType {
            name: "Marker",
            documentation: None,
            generic_params: None,
            parents: None,
        };
        let marker = TokenData::new(100, 106);
        let ty = SimpleType::Identifier(marker, None);
        let mut generator = TsGenerator::new();
        generator.set_source(FIXTURE_SOURCE);
        generator.type_hierarchy.insert_semantic_type(&MARKER);
        let mut errors = Vec::new();

        generator.on_simple_type(&ty, &mut errors);

        assert_eq!(errors.len(), 1);
        assert_eq!(
            errors[0].message,
            "TypeScript cannot represent type 'Marker' because it has no native mapping."
        );
    }

    #[test]
    fn typescript_reports_aliases_to_unmapped_static_types() {
        static MARKER: SemanticType = SemanticType {
            name: "Marker",
            documentation: None,
            generic_params: None,
            parents: None,
        };
        let alias = TokenData::new(107, 112);
        let ty = SimpleType::Identifier(alias, None);
        let mut generator = TsGenerator::new();
        generator.set_source(FIXTURE_SOURCE);
        generator.type_hierarchy.set_current_module("test");
        generator.type_hierarchy.register_module("test", Vec::new());
        generator.type_hierarchy.insert_semantic_type(&MARKER);
        generator.type_hierarchy.insert_declaration(
            "test",
            "Alias",
            TypeDeclarationInfo {
                generic_params: Vec::new(),
                parents: vec![OwnedType::named("Marker")],
                body: OwnedType::named("Marker"),
                transparent_alias: true,
            },
        );
        let mut errors = Vec::new();

        generator.on_simple_type(&ty, &mut errors);

        assert_eq!(errors.len(), 1);
        assert_eq!(
            errors[0].message,
            "TypeScript cannot represent type 'Marker' because it has no native mapping."
        );
    }

    #[test]
    fn key_trait_generics_include_all_native_typescript_key_types() {
        let parameter = TokenData::new(113, 114);
        let constraint = TokenData::new(115, 123);

        assert_eq!(
            format_generic_params(Some(&[(parameter, Some(constraint))]), FIXTURE_SOURCE),
            "<K extends string | number | bigint | symbol>"
        );
    }

    #[test]
    fn integer_literals_use_number_or_bigint_without_precision_loss() {
        let safe_token = TokenData::new(124, 140);
        let unsafe_token = TokenData::new(141, 157);
        let u64_token = TokenData::new(96, 99);
        let safe = Literal::Int(IntLiteral {
            value: 9_007_199_254_740_991_i64.into(),
            representation: IntegerRepresentation {
                signed: false,
                size: IntegerSize::Bits(53),
            },
            token: safe_token,
            cast: None,
        });
        let unsafe_integer = Literal::Int(IntLiteral {
            value: 9_007_199_254_740_992_i64.into(),
            representation: IntegerRepresentation {
                signed: false,
                size: IntegerSize::Bits(54),
            },
            token: unsafe_token,
            cast: None,
        });
        let explicit_u64 = Literal::Int(IntLiteral {
            value: 1.into(),
            representation: IntegerRepresentation {
                signed: false,
                size: IntegerSize::Bits(64),
            },
            token: safe_token,
            cast: Some(u64_token),
        });

        assert_eq!(literal_to_ts(&safe, FIXTURE_SOURCE), "9007199254740991");
        assert_eq!(
            literal_to_ts(&unsafe_integer, FIXTURE_SOURCE),
            "9007199254740992n"
        );
        assert_eq!(literal_to_ts(&explicit_u64, FIXTURE_SOURCE), "1n");
    }

    #[test]
    fn overprecise_float_reports_a_generation_error() {
        let token = TokenData::new(158, 178);
        let ty = SimpleType::Literal(Literal::Float(FloatLiteral {
            value: token.text(FIXTURE_SOURCE).parse().expect("valid decimal"),
            representation: FloatRepresentation {
                signed: true,
                precision: 19,
                scale: 18,
                size: FloatSize::Decimal,
            },
            token,
            cast: None,
        }));
        let mut generator = TsGenerator::new();
        generator.set_source(FIXTURE_SOURCE);
        let mut errors = Vec::new();

        generator.on_simple_type(&ty, &mut errors);

        assert_eq!(errors.len(), 1);
        assert!(errors[0].message.contains("cannot represent"));
    }

    #[test]
    fn exactly_representable_decimal_cast_uses_number() {
        let token = TokenData::new(179, 183);
        let decimal = TokenData::new(184, 191);
        let literal = Literal::Float(FloatLiteral {
            value: token.text(FIXTURE_SOURCE).parse().expect("valid decimal"),
            representation: FloatRepresentation {
                signed: true,
                precision: 3,
                scale: 2,
                size: FloatSize::Decimal,
            },
            token,
            cast: Some(decimal),
        });
        let ty = SimpleType::Literal(literal.clone());
        let mut generator = TsGenerator::new();
        generator.set_source(FIXTURE_SOURCE);
        let mut errors = Vec::new();

        generator.on_simple_type(&ty, &mut errors);

        assert!(errors.is_empty());
        assert_eq!(literal_to_ts(&literal, FIXTURE_SOURCE), "1.25");
    }

    #[test]
    fn test_ts_import_specifier_for_sibling_module() {
        assert_eq!(
            ts_import_specifier("models/user", "models/address"),
            "./address"
        );
    }

    #[test]
    fn test_ts_import_specifier_for_nested_module() {
        assert_eq!(
            ts_import_specifier("models/user", "models/common/address"),
            "./common/address"
        );
    }

    #[test]
    fn test_ts_import_specifier_for_parent_module() {
        assert_eq!(
            ts_import_specifier("models/user/profile", "models/address"),
            "../address"
        );
    }

    #[test]
    fn test_ts_import_specifier_for_different_root_branch() {
        assert_eq!(
            ts_import_specifier("features/auth/user", "shared/address"),
            "../../shared/address"
        );
    }

    #[test]
    fn test_ts_import_specifier_for_root_module() {
        assert_eq!(
            ts_import_specifier("main", "shared/address"),
            "./shared/address"
        );
    }

    #[test]
    fn override_output_folder_clears_existing_target_once_when_enabled() {
        let schema: serde_json::Value = serde_json::from_str(provide_config_schema()).unwrap();
        assert_eq!(
            schema["properties"]["override_output_folder"]["type"],
            "boolean"
        );

        let root = std::env::temp_dir().join(format!(
            "xenomorph-ts-override-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let make_scope = |module_path: &str| ScopeInfo {
            module_path: module_path.into(),
            abs_path: root.join(format!("{module_path}.xen")),
            own_types: Vec::new(),
            imported_types: HashMap::new(),
            import_selections: HashMap::new(),
            builtin_types: std::collections::HashSet::new(),
            known_annotations: std::collections::HashSet::new(),
            type_hierarchy: TypeHierarchy::default(),
            annotations: HashMap::new(),
        };

        let keep_dir = root.join("keep");
        fs::create_dir_all(&keep_dir).unwrap();
        fs::write(keep_dir.join("stale.ts"), "stale").unwrap();
        let mut keep_config = Config::default_with_workdir(root.clone());
        keep_config.plugins.config.insert(
            NAME.into(),
            "{ output = 'keep' }".parse::<ConfigValue>().unwrap(),
        );
        let mut generator = configured_generator(&keep_config);
        generator.on_before_module(&make_scope("first"));
        generator.on_after_module(&make_scope("first"));
        assert!(keep_dir.join("stale.ts").exists());
        assert!(keep_dir.join("first.ts").exists());

        let clean_dir = root.join("clean");
        fs::create_dir_all(clean_dir.join("nested")).unwrap();
        fs::write(clean_dir.join("stale.ts"), "stale").unwrap();
        fs::write(clean_dir.join("nested/old.ts"), "old").unwrap();
        let mut clean_config = Config::default_with_workdir(root.clone());
        clean_config.plugins.config.insert(
            NAME.into(),
            "{ output = 'clean', override_output_folder = true }"
                .parse::<ConfigValue>()
                .unwrap(),
        );
        for module in ["first", "second"] {
            let scope = make_scope(module);
            let mut generator = configured_generator(&clean_config);
            generator.on_before_module(&scope);
            generator.on_after_module(&scope);
        }
        assert!(!clean_dir.join("stale.ts").exists());
        assert!(!clean_dir.join("nested").exists());
        assert!(clean_dir.join("first.ts").exists());
        assert!(clean_dir.join("second.ts").exists());

        fs::remove_dir_all(&root).unwrap();
    }
}
