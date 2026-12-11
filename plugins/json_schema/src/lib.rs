use std::collections::{
    HashMap,
    HashSet,
};
use std::fs;
use std::path::{
    Path,
    PathBuf,
};
use std::str::FromStr;

use serde_json::{
    json,
    Map,
    Value,
};
use xenomorph_common::config::{
    Config,
    ConfigValue,
};
use xenomorph_common::parser::{
    Annotation,
    Declaration,
    Expr,
    KeyValExpr,
    Literal,
    SetType,
    SimpleType,
    Type,
    XenoType,
};
use xenomorph_common::plugins::XenoPlugin;
use xenomorph_common::semantic::{
    is_type_utility,
    literal_to_owned,
    simple_to_owned_type,
    unsupported_target_type_diagnostic,
    use_type_override,
    AnalyzerListener,
    OwnedLiteral,
    OwnedType,
    ScopeInfo,
    TypeHierarchy,
    XenoAnnotation,
    USETYPE,
};
use xenomorph_common::utils::{
    extract_documentation,
    prepare_output_folder,
};
use xenomorph_common::{
    TokenData,
    XenoDiagSeverity,
    XenoDiagnostic,
};

// ── Plugin registration ─────────────────────────────────────────────

static NAME: &str = "json_schema";
static VERSION: &str = env!("CARGO_PKG_VERSION");
static PLUGIN: XenoPlugin = XenoPlugin {
    name: NAME,
    namespace: "json_schema",
    version: VERSION,
    initialize: None,
    shutdown: None,
    provide_types: None,
    provide_annotations: Some(provide_annotations),
    provide_custom_declarations: None,
    provide_config_schema: Some(provide_config_schema),
    register_generator: Some(create_generator),
    register_analyzer: None,
};

fn provide_annotations() -> &'static [&'static XenoAnnotation] {
    static ANNOTATIONS: &[&XenoAnnotation] = &[&USETYPE];
    ANNOTATIONS
}

fn provide_config_schema() -> &'static str {
    r#"{
        "type": "object",
        "description": "JSON Schema generator.",
        "properties": {
            "output": {
                "type": "string",
                "description": "Output directory for generated .schema.json files, relative to the workspace root. If omitted, files are written next to their .xen sources."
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

xenomorph_common::export_plugin!(PLUGIN);

const DRAFT: &str = "https://json-schema.org/draft/2020-12/schema";

// ── Generator listener ──────────────────────────────────────────────

struct JsonSchemaGenerator {
    source: String,
    workdir: PathBuf,
    /// Accumulated `$defs` for the current module.
    defs: Map<String, Value>,
    abs_path: PathBuf,
    module_path: String,
    /// Output directory override from `[plugins.json_schema].output`.
    /// If None, writes `.schema.json` files next to the `.xen` source files.
    output_dir: Option<PathBuf>,
    override_output_folder: bool,
    /// Imported types keyed by module path, for resolving `$ref` targets.
    imported_types: HashMap<String, Vec<String>>,
    import_selections: HashMap<String, Vec<String>>,
    /// Types declared in the current module. Local names take precedence over
    /// same-named declarations in imported modules.
    own_types: HashSet<String>,
    /// Complete semantic graph used to distinguish schema declarations from
    /// static types that require an explicit JSON Schema mapping.
    type_hierarchy: TypeHierarchy,
    /// Annotation arguments are metadata and are not emitted as schema values.
    annotation_depth: usize,
}

struct SchemaContext<'ast, 'src> {
    declarations: HashMap<&'src str, &'ast Declaration>,
    substitutions: Vec<HashMap<String, Value>>,
    resolving_specializations: HashSet<String>,
}

impl SchemaContext<'_, '_> {
    fn substitution(&self, name: &str) -> Option<&Value> {
        self.substitutions
            .iter()
            .rev()
            .find_map(|substitutions| substitutions.get(name))
    }
}

fn create_generator(config: &Config) -> Box<dyn for<'a> AnalyzerListener<'a>> {
    Box::new(configured_generator(config))
}

fn configured_generator(config: &Config) -> JsonSchemaGenerator {
    let mut generator = JsonSchemaGenerator::new();
    generator.workdir = config.workdir.clone();
    let plugin_configs = &config.plugins.config;

    if let Some(ConfigValue::Table(cfg)) = plugin_configs.get("json_schema") {
        if let Some(ConfigValue::String(output)) = cfg.get("output") {
            generator.output_dir = Some(PathBuf::from(output));
        }
        if let Some(ConfigValue::Boolean(override_output_folder)) =
            cfg.get("override_output_folder")
        {
            generator.override_output_folder = *override_output_folder;
        }
    }

    generator
}

impl JsonSchemaGenerator {
    fn new() -> Self {
        Self {
            source: String::new(),
            workdir: PathBuf::new(),
            defs: Map::new(),
            abs_path: PathBuf::new(),
            module_path: String::new(),
            output_dir: None,
            override_output_folder: false,
            imported_types: HashMap::new(),
            import_selections: HashMap::new(),
            own_types: HashSet::new(),
            type_hierarchy: TypeHierarchy::default(),
            annotation_depth: 0,
        }
    }

    /// Resolves the module path that provides a given (non-builtin) type name.
    fn provider_of(&self, name: &str) -> Option<&str> {
        for (module_path, names) in &self.imported_types {
            if names.iter().any(|n| n == name) {
                return Some(module_path.as_str());
            }
        }
        None
    }

    /// Builds a `$ref` value pointing at a named type, resolving cross-module
    /// references to a relative `.schema.json` file path.
    fn ref_for(&self, name: &str) -> Value {
        let provider = if self.own_types.contains(name) {
            None
        } else {
            self.provider_of(name)
        };
        match provider {
            Some(provider) => {
                let rel = schema_ref_path(&self.module_path, provider);
                json!({ "$ref": format!("{rel}#/$defs/{name}") })
            }
            None => json!({ "$ref": format!("#/$defs/{name}") }),
        }
    }

    fn ref_with_arguments(&self, name: &str, arguments: Vec<Value>) -> Value {
        let mut schema = self.ref_for(name);
        if let Value::Object(map) = &mut schema {
            map.insert(
                "x-xenomorph-generic-arguments".to_string(),
                Value::Array(arguments),
            );
        }
        schema
    }

    fn type_decl_to_schema(
        &self,
        docs: &Option<String>,
        name: &str,
        generics: Option<&[(TokenData, Option<TokenData>)]>,
        t: &XenoType,
        context: &mut SchemaContext<'_, '_>,
    ) -> Value {
        let generic_parameters = generics.unwrap_or(&[]);
        let mut generic_defs = Map::new();
        let mut parameter_refs = HashMap::new();

        for (parameter, constraint) in generic_parameters {
            generic_defs.insert(
                parameter.text(&self.source).to_string(),
                self.generic_parameter_schema(
                    parameter.text(&self.source),
                    constraint.map(|constraint| constraint.text(&self.source)),
                    context,
                ),
            );
            parameter_refs.insert(
                parameter.text(&self.source).to_string(),
                json!({
                    "$ref": format!(
                        "#/$defs/{}/$defs/{}",
                        escape_json_pointer_token(name),
                        escape_json_pointer_token(parameter.text(&self.source))
                    )
                }),
            );
        }

        if !parameter_refs.is_empty() {
            context.substitutions.push(parameter_refs);
        }
        let mut schema = self.anonym_type_to_schema(t, context);
        if !generic_parameters.is_empty() {
            context.substitutions.pop();
        }

        if let Value::Object(map) = &mut schema {
            map.insert("title".to_string(), json!(name));
            if let Some(doc) = docs {
                map.insert("description".to_string(), json!(doc.trim()));
            }
            if !generic_defs.is_empty() {
                map.insert("$defs".to_string(), Value::Object(generic_defs));
                map.insert(
                    "x-xenomorph-generic-parameters".to_string(),
                    Value::Array(
                        generic_parameters
                            .iter()
                            .map(|(parameter, constraint)| {
                                let mut metadata = Map::new();
                                metadata.insert(
                                    "name".to_string(),
                                    json!(parameter.text(&self.source)),
                                );
                                if let Some(constraint) = constraint {
                                    metadata.insert(
                                        "constraint".to_string(),
                                        json!(constraint.text(&self.source)),
                                    );
                                }
                                Value::Object(metadata)
                            })
                            .collect(),
                    ),
                );
            }
        }
        schema
    }

    fn generic_parameter_schema(
        &self,
        name: &str,
        constraint: Option<&str>,
        context: &mut SchemaContext<'_, '_>,
    ) -> Value {
        let inner =
            constraint.map(|constraint| constraint.strip_prefix('?').unwrap_or(constraint).trim());
        let mut schema = inner
            .and_then(trait_constraint_to_schema)
            .or_else(|| inner.and_then(builtin_to_schema))
            .or_else(|| {
                inner
                    .filter(|constraint| {
                        self.own_types.contains(*constraint)
                            || self.provider_of(constraint).is_some()
                    })
                    .map(|constraint| self.named_type_to_schema(constraint, None, context))
            })
            .unwrap_or_else(|| json!({}));

        if constraint.is_some_and(|constraint| constraint.starts_with('?')) {
            schema = json!({ "anyOf": [schema, { "type": "null" }] });
        }

        if let Value::Object(map) = &mut schema {
            map.insert("x-xenomorph-generic-parameter".to_string(), json!(name));
            if let Some(constraint) = constraint {
                map.insert("x-xenomorph-constraint".to_string(), json!(constraint));
            }
        }
        schema
    }

    fn anonym_type_to_schema(&self, ty: &XenoType, context: &mut SchemaContext<'_, '_>) -> Value {
        let mut base = self.type_to_schema(&ty.0, context);
        apply_annotations(&mut base, &ty.1, &self.source);
        base
    }

    fn type_to_schema(&self, ty: &Type, context: &mut SchemaContext<'_, '_>) -> Value {
        match ty {
            Type::Simple(simple) => self.simple_type_to_schema(simple, context),
            Type::Tuple(items) => self.list_to_schema(items, context),
            Type::Set(set) => self.set_to_schema(set, context),
            Type::Struct(fields) => self.struct_to_schema(fields, context),
            Type::Enum(variants) => self.enum_to_schema(variants, context),
            Type::Sum(items) => json!({
                "anyOf": unique_schemas(
                    items
                        .iter()
                        .map(|item| self.simple_type_to_schema(item, context))
                )
            }),
            Type::Intersection(items) => {
                if let Some(schema) = self.dict_intersection_schema(items, context) {
                    return schema;
                }
                json!({
                    "allOf": unique_schemas(
                        items
                            .iter()
                            .map(|item| self.simple_type_to_schema(item, context))
                    )
                })
            }
        }
    }

    /// `allOf` with a closed struct rejects every extra key, so a struct
    /// intersected with a `Dict` is merged into one object whose extra keys
    /// follow the dict value type.
    fn dict_intersection_schema(
        &self,
        items: &[SimpleType],
        context: &SchemaContext<'_, '_>,
    ) -> Option<Value> {
        if !context.substitutions.is_empty() {
            return None;
        }
        let candidate = OwnedType::Intersection(
            items
                .iter()
                .map(|item| simple_to_owned_type(item, &self.source))
                .collect(),
        );
        let shape = self.type_hierarchy.struct_shape(&candidate).ok()??;
        shape.extra_value_type()?;
        Some(self.owned_type_to_schema(&candidate))
    }

    fn simple_type_to_schema(&self, ty: &SimpleType, context: &mut SchemaContext<'_, '_>) -> Value {
        let base = match ty.inner() {
            SimpleType::Literal(literal) => literal_to_schema(literal, &self.source),
            SimpleType::Identifier(identifier, arguments) => self.named_type_to_schema(
                identifier.text(&self.source),
                arguments.as_deref(),
                context,
            ),
            SimpleType::Array(identifier, arguments) => json!({
                "type": "array",
                "items": self.named_type_to_schema(identifier.text(&self.source), arguments.as_deref(), context),
            }),
            SimpleType::Optional(_) => unreachable!("inner() unwraps every optional layer"),
        };

        if ty.is_optional() {
            json!({ "anyOf": [base, { "type": "null" }] })
        } else {
            base
        }
    }

    fn named_type_to_schema(
        &self,
        name: &str,
        arguments: Option<&[SimpleType]>,
        context: &mut SchemaContext<'_, '_>,
    ) -> Value {
        if arguments.is_none() {
            if let Some(substitution) = context.substitution(name) {
                return substitution.clone();
            }
        }

        if is_type_utility(name) {
            if let Some(schema) = self.utility_to_schema(name, arguments.unwrap_or_default()) {
                return schema;
            }
        }

        if let ("Dict", Some([_, value])) = (name, arguments) {
            return json!({
                "type": "object",
                "additionalProperties": self.simple_type_to_schema(value, context),
            });
        }

        let Some(arguments) = arguments.filter(|arguments| !arguments.is_empty()) else {
            return self.identifier_to_schema(name);
        };
        let argument_schemas = arguments
            .iter()
            .map(|argument| self.simple_type_to_schema(argument, context))
            .collect::<Vec<_>>();

        if let Some(Declaration::Type {
            generics: Some(parameters),
            ty,
            ..
        }) = context.declarations.get(name).copied()
        {
            if parameters.len() == argument_schemas.len() {
                let specialization_key = format!(
                    "{name}:{}",
                    serde_json::to_string(&argument_schemas).unwrap_or_default()
                );
                if context
                    .resolving_specializations
                    .insert(specialization_key.clone())
                {
                    let substitutions = parameters
                        .iter()
                        .zip(argument_schemas)
                        .map(|((parameter, _), argument)| {
                            (parameter.text(&self.source).to_string(), argument)
                        })
                        .collect();
                    context.substitutions.push(substitutions);
                    let schema = self.anonym_type_to_schema(ty, context);
                    context.substitutions.pop();
                    context
                        .resolving_specializations
                        .remove(&specialization_key);
                    return schema;
                }
            }
        }

        self.ref_with_arguments(name, argument_schemas)
    }

    /// Type utilities are operations, so they are evaluated into a concrete
    /// schema rather than referenced by name.
    fn utility_to_schema(&self, name: &str, arguments: &[SimpleType]) -> Option<Value> {
        let candidate = OwnedType::Named {
            name: name.to_string(),
            arguments: arguments
                .iter()
                .map(|ty| simple_to_owned_type(ty, &self.source))
                .collect(),
        };
        let evaluated = self.type_hierarchy.evaluate_type(&candidate).ok()?;
        (evaluated != candidate).then(|| self.owned_type_to_schema(&evaluated))
    }

    fn owned_type_to_schema(&self, ty: &OwnedType) -> Value {
        match ty {
            OwnedType::Named { name, arguments }
            | OwnedType::Qualified {
                name, arguments, ..
            } if name == "Dict" => match arguments.as_slice() {
                [_, value] => json!({
                    "type": "object",
                    "additionalProperties": self.owned_type_to_schema(value),
                }),
                _ => json!({ "type": "object" }),
            },
            OwnedType::Named { name, arguments }
            | OwnedType::Qualified {
                name, arguments, ..
            } => match builtin_to_schema(name) {
                Some(schema) => schema,
                None if arguments.is_empty() => self.ref_for(name),
                None => self.ref_with_arguments(
                    name,
                    arguments
                        .iter()
                        .map(|argument| self.owned_type_to_schema(argument))
                        .collect(),
                ),
            },
            OwnedType::Array(inner) => json!({
                "type": "array",
                "items": self.owned_type_to_schema(inner),
            }),
            OwnedType::Optional(inner) => json!({
                "anyOf": [self.owned_type_to_schema(inner), { "type": "null" }]
            }),
            OwnedType::Literal(literal) => owned_literal_to_schema(literal),
            OwnedType::Tuple(items) => {
                let items = items
                    .iter()
                    .map(|item| self.owned_type_to_schema(item))
                    .collect::<Vec<_>>();
                let count = items.len();
                json!({
                    "type": "array",
                    "prefixItems": items,
                    "minItems": count,
                    "maxItems": count,
                })
            }
            OwnedType::Set(set) => {
                if let Some(values) = &set.values {
                    return literal_set_schema(
                        set.element_type
                            .as_deref()
                            .map(|element| self.owned_type_to_schema(element)),
                        values.iter().map(owned_literal_to_json).collect(),
                    );
                }
                json!({
                    "type": "array",
                    "uniqueItems": true,
                    "items": set
                        .element_type
                        .as_deref()
                        .map_or_else(|| json!({}), |element| self.owned_type_to_schema(element)),
                })
            }
            OwnedType::Struct(fields) => {
                let mut properties = Map::new();
                let mut required = Vec::new();
                for field in fields {
                    let mut schema = self.owned_type_to_schema(&field.ty);
                    if let (Value::Object(map), Some(documentation)) =
                        (&mut schema, field.documentation.as_deref())
                    {
                        map.insert("description".to_string(), json!(documentation));
                    }
                    properties.insert(field.name.clone(), schema);
                    if !matches!(field.ty, OwnedType::Optional(_)) {
                        required.push(json!(field.name));
                    }
                }
                let mut schema = Map::new();
                schema.insert("type".to_string(), json!("object"));
                schema.insert("properties".to_string(), Value::Object(properties));
                if !required.is_empty() {
                    schema.insert("required".to_string(), Value::Array(required));
                }
                schema.insert("additionalProperties".to_string(), json!(false));
                Value::Object(schema)
            }
            OwnedType::Enum(variants) => json!({
                "oneOf": variants
                    .iter()
                    .map(|variant| json!({
                        "type": "object",
                        "properties": {
                            "kind": { "const": variant.name },
                            "value": self.owned_type_to_schema(&variant.ty),
                        },
                        "required": ["kind", "value"],
                        "additionalProperties": false,
                    }))
                    .collect::<Vec<_>>()
            }),
            OwnedType::Sum(items) => json!({
                "anyOf": unique_schemas(items.iter().map(|item| self.owned_type_to_schema(item)))
            }),
            OwnedType::Intersection(items) => {
                if let Some((shape, extra)) = self
                    .type_hierarchy
                    .struct_shape(ty)
                    .ok()
                    .flatten()
                    .and_then(|shape| shape.extra_value_type().map(|extra| (shape, extra)))
                {
                    let mut schema = self.owned_type_to_schema(&OwnedType::Struct(shape.fields));
                    schema["additionalProperties"] = self.owned_type_to_schema(&extra);
                    return schema;
                }
                json!({
                    "allOf": unique_schemas(items.iter().map(|item| self.owned_type_to_schema(item)))
                })
            }
            OwnedType::Generic { name, .. } => json!({ "x-xenomorph-generic-parameter": name }),
        }
    }

    fn identifier_to_schema(&self, name: &str) -> Value {
        match builtin_to_schema(name) {
            Some(schema) => schema,
            None => self.ref_for(name),
        }
    }

    fn list_to_schema(&self, inner: &[SimpleType], context: &mut SchemaContext<'_, '_>) -> Value {
        let items: Vec<Value> = inner
            .iter()
            .map(|item| self.simple_type_to_schema(item, context))
            .collect();
        let count = items.len();
        let mut schema = json!({
            "type": "array",
            "prefixItems": items,
            "minItems": count,
            "maxItems": count,
        });
        if inner
            .iter()
            .all(|item| matches!(item, SimpleType::Literal(_)))
        {
            schema["const"] = Value::Array(
                inner
                    .iter()
                    .filter_map(|item| match item {
                        SimpleType::Literal(literal) => Some(literal_to_json(literal)),
                        _ => None,
                    })
                    .collect(),
            );
        }
        schema
    }

    fn set_to_schema(&self, set: &SetType, context: &mut SchemaContext<'_, '_>) -> Value {
        if let Some(values) = &set.values {
            let element = set
                .element_type
                .as_ref()
                .map(|element| self.simple_type_to_schema(element, context));
            return literal_set_schema(element, values.iter().map(literal_to_json).collect());
        }
        let items = set.element_type.as_ref().map_or_else(
            || json!({}),
            |element| self.simple_type_to_schema(element, context),
        );
        json!({
            "type": "array",
            "uniqueItems": true,
            "items": items,
        })
    }

    fn struct_to_schema(
        &self,
        fields: &[KeyValExpr],
        context: &mut SchemaContext<'_, '_>,
    ) -> Value {
        let mut properties = Map::new();
        let mut required: Vec<Value> = Vec::new();

        for (key, value, docs) in fields {
            let schema = with_description(
                self.simple_type_to_schema(value, context),
                *docs,
                &self.source,
            );
            properties.insert(key.text(&self.source).to_string(), schema);
            if !is_optional(value) {
                required.push(json!(key.text(&self.source)));
            }
        }

        let mut obj = Map::new();
        obj.insert("type".to_string(), json!("object"));
        obj.insert("properties".to_string(), Value::Object(properties));
        if !required.is_empty() {
            obj.insert("required".to_string(), Value::Array(required));
        }
        obj.insert("additionalProperties".to_string(), json!(false));
        Value::Object(obj)
    }

    fn enum_to_schema(
        &self,
        variants: &[KeyValExpr],
        context: &mut SchemaContext<'_, '_>,
    ) -> Value {
        let all_numeric = variants.iter().all(|(_, value, _)| {
            matches!(
                value,
                SimpleType::Literal(Literal::Int(_) | Literal::Float(_))
            )
        });

        let has_docs = variants.iter().any(|(_, _, docs)| docs.is_some());

        if all_numeric && !has_docs {
            let members: Vec<Value> = variants
                .iter()
                .filter_map(|(_, value, _)| match value {
                    SimpleType::Literal(literal) => Some(literal_to_json(literal)),
                    _ => None,
                })
                .collect();
            json!({ "enum": members })
        } else if all_numeric {
            let members: Vec<Value> = variants
                .iter()
                .filter_map(|(_, value, docs)| match value {
                    SimpleType::Literal(literal) => Some(with_description(
                        json!({ "const": literal_to_json(literal) }),
                        *docs,
                        &self.source,
                    )),
                    _ => None,
                })
                .collect();
            json!({ "oneOf": members })
        } else {
            // Discriminated union keyed by "kind".
            let members: Vec<Value> = variants
                .iter()
                .map(|(key, value, docs)| {
                    with_description(
                        json!({
                            "type": "object",
                            "properties": {
                                "kind": { "const": key.text(&self.source) },
                                "value": self.simple_type_to_schema(value, context),
                            },
                            "required": ["kind", "value"],
                            "additionalProperties": false,
                        }),
                        *docs,
                        &self.source,
                    )
                })
                .collect();
            json!({ "oneOf": members })
        }
    }
}

impl<'src> AnalyzerListener<'src> for JsonSchemaGenerator {
    fn set_source(&mut self, source: &str) {
        self.source.clear();
        self.source.push_str(source);
    }
    fn on_before_module(&mut self, scope: &ScopeInfo) {
        self.abs_path = scope.abs_path.clone();
        self.module_path = scope.module_path.clone();
        self.imported_types = scope.imported_types.clone();
        self.import_selections = scope.import_selections.clone();
        self.own_types = scope.own_types.iter().cloned().collect();
        self.type_hierarchy = scope.type_hierarchy.clone();
        self.annotation_depth = 0;
        self.defs.clear();
    }

    fn on_before_ast(
        &mut self,
        ast: &[Declaration],
        errors: &mut Vec<xenomorph_common::XenoDiagnostic>,
    ) {
        let declarations = ast
            .iter()
            .filter_map(|declaration| match declaration {
                Declaration::Type { name, .. } => Some((name.text(&self.source), declaration)),
                Declaration::Import { .. } | Declaration::Custom { .. } => None,
            })
            .collect::<HashMap<_, _>>();
        self.own_types = declarations
            .keys()
            .map(|name| (*name).to_string())
            .collect();
        let mut context = SchemaContext {
            declarations,
            substitutions: Vec::new(),
            resolving_specializations: HashSet::new(),
        };

        for decl in ast {
            if let Declaration::Import {
                public: Some(_),
                path,
                names,
                ..
            } = decl
            {
                for name in names {
                    let text = name.text(&self.source);
                    if text == "*" {
                        for name in self
                            .import_selections
                            .get(&path.join("/"))
                            .into_iter()
                            .flatten()
                        {
                            self.defs.insert(name.clone(), self.ref_for(name));
                        }
                    } else {
                        self.defs.insert(text.to_string(), self.ref_for(text));
                    }
                }
            }
            if let Declaration::Type {
                docs,
                name,
                generics,
                ty: t,
                ..
            } = decl
            {
                let schema = match use_type_override(&t.1, "json_schema", &self.source) {
                    Some(Expr::Type(Type::Simple(SimpleType::Literal(Literal::String(
                        code,
                        token,
                    ))))) => serde_json::from_str(code).unwrap_or_else(|error| {
                        errors.push(XenoDiagnostic {
                            tags: vec![],
                            location: *token,
                            message: format!(
                                "Invalid JSON Schema in @json_schema::usetype: {error}"
                            ),
                            severity: XenoDiagSeverity::Err,
                        });
                        json!({})
                    }),
                    Some(Expr::Type(override_type)) => self
                        .anonym_type_to_schema(&(override_type.clone(), Vec::new()), &mut context),
                    _ => self.type_decl_to_schema(
                        docs,
                        name.text(&self.source),
                        generics.as_deref(),
                        t,
                        &mut context,
                    ),
                };
                self.defs
                    .insert(name.text(&self.source).to_string(), schema);
            }
        }
    }

    fn on_simple_type(&mut self, ty: &SimpleType, errors: &mut Vec<XenoDiagnostic>) {
        if self.annotation_depth == 0 {
            if let Some(diagnostic) = unsupported_target_type_diagnostic(
                "JSON Schema",
                ty,
                &self.type_hierarchy,
                &self.source,
                |name| builtin_to_schema(name).is_some(),
            ) {
                errors.push(diagnostic);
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
        let document = json!({
            "$schema": DRAFT,
            "$id": format!("{}.schema.json", scope.module_path),
            "$defs": Value::Object(self.defs.clone()),
        });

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
                    "{}.schema.json",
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
            None => with_schema_extension(&self.abs_path),
        };

        let contents = serde_json::to_string_pretty(&document).unwrap_or_else(|_| "{}".to_string());
        match fs::write(&out_path, contents) {
            Ok(_) => println!("✓ {} → {}", scope.module_path, out_path.display()),
            Err(e) => eprintln!("✗ {} — failed to write: {}", scope.module_path, e),
        }
    }
}

// ── Schema combination & annotations ────────────────────────────────

fn trait_constraint_to_schema(name: &str) -> Option<Value> {
    match name {
        "Numeric" | "NumberLiteral" => Some(json!({ "type": "number" })),
        "IntegerLiteral" => Some(json!({ "type": "integer" })),
        "StringLiteral" => Some(json!({ "type": "string" })),
        "BoolLiteral" => Some(json!({ "type": "boolean" })),
        "KeyTrait" => Some(json!({
            "anyOf": [
                { "type": "string" },
                { "type": "number" },
            ]
        })),
        "HasLength" => Some(json!({
            "anyOf": [
                { "type": "string" },
                { "type": "array" },
                { "type": "object" },
            ]
        })),
        _ => None,
    }
}

/// Applies xenomorph annotations as JSON Schema keywords. The
/// keyword used for length depends on whether the base schema is a string or
/// an array.
fn apply_annotations(schema: &mut Value, annotations: &[Annotation], source: &str) {
    // Boolean schemas cannot carry metadata directly. Preserve their validation
    // behavior while making room for the annotation keyword.
    if schema.is_boolean()
        && annotations
            .iter()
            .any(|annotation| annotation.ident.text(source) == "deprecated")
    {
        *schema = json!({ "allOf": [schema.clone()] });
    }
    let is_array = schema_type_is(schema, "array");
    let map = match schema {
        Value::Object(map) => map,
        _ => return,
    };

    for annotation in annotations {
        let number = first_number_arg(&annotation.params);
        match annotation.ident.text(source) {
            "min" => insert_number(map, "minimum", number),
            "max" => insert_number(map, "maximum", number),
            "gt" => insert_number(map, "exclusiveMinimum", number),
            "lt" => insert_number(map, "exclusiveMaximum", number),
            "multipleof" => insert_number(map, "multipleOf", number),
            "deprecated" => {
                map.insert("deprecated".to_string(), json!(true));
            }
            "len" => {
                if let Some(n) = number {
                    if is_array {
                        map.insert("minItems".to_string(), json!(n));
                        map.insert("maxItems".to_string(), json!(n));
                    } else {
                        map.insert("minLength".to_string(), json!(n));
                        map.insert("maxLength".to_string(), json!(n));
                    }
                }
            }
            "minlen" => insert_number(map, if is_array { "minItems" } else { "minLength" }, number),
            "maxlen" => insert_number(map, if is_array { "maxItems" } else { "maxLength" }, number),
            "match" => {
                if let Some(pattern) = first_regex_arg(&annotation.params, source) {
                    map.insert("pattern".to_string(), json!(pattern));
                }
            }
            _ => {}
        }
    }
}

fn insert_number(map: &mut Map<String, Value>, key: &str, number: Option<Value>) {
    if let Some(n) = number {
        map.insert(key.to_string(), n);
    }
}

fn first_number_arg(args: &[Expr]) -> Option<Value> {
    for arg in args {
        if let Expr::Type(Type::Simple(SimpleType::Literal(
            literal @ (Literal::Int(_) | Literal::Float(_)),
        ))) = arg
        {
            return Some(literal_to_json(literal));
        }
    }
    None
}

fn first_regex_arg(args: &[Expr], source: &str) -> Option<String> {
    args.iter().find_map(|arg| match arg {
        Expr::Regex(token) => Some(regex_source(token.text(source))),
        _ => None,
    })
}

fn schema_type_is(schema: &Value, expected: &str) -> bool {
    schema
        .get("type")
        .and_then(Value::as_str)
        .map(|t| t == expected)
        .unwrap_or(false)
}

// ── Builtin type mapping ────────────────────────────────────────────

fn builtin_to_schema(name: &str) -> Option<Value> {
    let schema = match name {
        "NEVER" => json!(false),
        "string" | "strong_password" => json!({ "type": "string" }),
        "char" => json!({ "type": "string", "minLength": 1, "maxLength": 1 }),
        "uuid" => json!({ "type": "string", "format": "uuid" }),
        "email" => json!({ "type": "string", "format": "email" }),
        "url" => json!({ "type": "string", "format": "uri" }),
        "hostname" => json!({ "type": "string", "format": "hostname" }),
        "ip" => json!({ "type": "string", "anyOf": [{ "format": "ipv4" }, { "format": "ipv6" }] }),
        "ipv4" => json!({ "type": "string", "format": "ipv4" }),
        "ipv6" => json!({ "type": "string", "format": "ipv6" }),
        "date" => json!({ "type": "string", "format": "date" }),
        "datetime" => json!({ "type": "string", "format": "date-time" }),
        "duration" => json!({ "type": "string", "format": "duration" }),
        "semver" => json!({
            "type": "string",
            "pattern": "^\\d+\\.\\d+\\.\\d+(?:-[0-9A-Za-z-.]+)?(?:\\+[0-9A-Za-z-.]+)?$"
        }),
        "regex" => json!({ "type": "string", "format": "regex" }),
        "xml" | "yaml" | "json" | "toml" | "csv" | "tsv" => json!({ "type": "string" }),
        "binary" => json!({ "type": "string", "contentEncoding": "base64" }),
        "file" => json!({ "type": "string", "format": "binary" }),
        "bool" => json!({ "type": "boolean" }),
        "number" | "f32" | "f64" | "decimal" => json!({ "type": "number" }),
        "integer" | "bigint" => json!({ "type": "integer" }),
        "any" => json!({}),
        "null" => json!({ "type": "null" }),
        "Dict" => json!({ "type": "object" }),
        _ => return integer_schema(name),
    };
    Some(schema)
}

/// Builds an `integer` schema with bounds for sized int types like `u8`/`i16`.
fn integer_schema(name: &str) -> Option<Value> {
    let bits: u32 = name.get(1..).and_then(|b| b.parse().ok())?;
    if !matches!(bits, 4 | 8 | 16 | 32 | 64 | 128) {
        return None;
    }
    let signed = match name.as_bytes().first() {
        Some(b'i') => true,
        Some(b'u') => false,
        _ => return None,
    };

    let mut schema = Map::new();
    schema.insert("type".to_string(), json!("integer"));

    if signed {
        let half_range = num_bigint::BigInt::from(1_u8) << (bits - 1);
        schema.insert(
            "minimum".to_string(),
            exact_json_number(&-half_range.clone()),
        );
        schema.insert(
            "maximum".to_string(),
            exact_json_number(&(half_range - 1_u8)),
        );
    } else {
        schema.insert("minimum".to_string(), json!(0));
        let max = (num_bigint::BigInt::from(1_u8) << bits) - 1_u8;
        schema.insert("maximum".to_string(), exact_json_number(&max));
    }

    Some(Value::Object(schema))
}

// ── Literal & misc helpers ──────────────────────────────────────────

/// Distinct source types can map to the same schema (e.g. `f64` and `decimal`).
fn unique_schemas(schemas: impl Iterator<Item = Value>) -> Vec<Value> {
    let mut unique = Vec::new();
    for schema in schemas {
        if !unique.contains(&schema) {
            unique.push(schema);
        }
    }
    unique
}

/// A prefilled set is a value type accepting exactly its literals. The
/// element schema (or the literals' shared JSON type) keeps its constraints.
fn literal_set_schema(element: Option<Value>, values: Vec<Value>) -> Value {
    let mut schema = match element {
        Some(Value::Object(schema)) => schema,
        _ => {
            let mut schema = Map::new();
            let mut types = values.iter().map(|value| match value {
                Value::String(_) => "string",
                Value::Bool(_) => "boolean",
                Value::Number(number) if number.is_i64() || number.is_u64() => "integer",
                Value::Number(_) => "number",
                _ => "",
            });
            if let Some(first) = types.next() {
                let common = types.try_fold(first, |common, ty| match (common, ty) {
                    (left, right) if left == right => Some(left),
                    ("integer", "number") | ("number", "integer") => Some("number"),
                    _ => None,
                });
                if let Some(common) = common.filter(|common| !common.is_empty()) {
                    schema.insert("type".to_string(), json!(common));
                }
            }
            schema
        }
    };
    schema.insert("enum".to_string(), Value::Array(values));
    Value::Object(schema)
}

fn literal_to_json(lit: &Literal) -> Value {
    match lit {
        Literal::Int(integer) => exact_json_number(&integer.value),
        Literal::Float(float) => exact_json_number(&float.value),
        Literal::String(s, _) => json!(s),
        Literal::Boolean(b, _) => json!(b),
    }
}

fn owned_literal_to_json(literal: &OwnedLiteral) -> Value {
    match literal {
        OwnedLiteral::Integer { value, .. } => exact_json_number(value),
        OwnedLiteral::Float { value, .. } => exact_json_number(value),
        OwnedLiteral::String(value) => json!(value),
        OwnedLiteral::Boolean(value) => json!(value),
    }
}

fn owned_literal_to_schema(literal: &OwnedLiteral) -> Value {
    let mut schema = match integer_schema(literal.semantic_type_name())
        .or_else(|| builtin_to_schema(literal.semantic_type_name()))
    {
        Some(Value::Object(schema)) => schema,
        _ => Map::new(),
    };
    schema.insert("const".to_string(), owned_literal_to_json(literal));
    Value::Object(schema)
}

fn literal_to_schema(literal: &Literal, source: &str) -> Value {
    owned_literal_to_schema(&literal_to_owned(literal, source))
}

fn exact_json_number(value: &impl ToString) -> Value {
    serde_json::Number::from_str(&value.to_string())
        .map(Value::Number)
        .expect("BigInt and BigDecimal values are valid JSON numbers")
}

/// Extracts the pattern body from a regex literal like `/foo/i`.
fn regex_source(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(stripped) = trimmed.strip_prefix('/') {
        if let Some(end) = stripped.rfind('/') {
            return stripped[..end].to_string();
        }
    }
    trimmed.to_string()
}

fn is_optional(ty: &SimpleType) -> bool {
    ty.is_optional()
}

fn with_description(
    mut schema: Value,
    docs: Option<xenomorph_common::TokenData>,
    source: &str,
) -> Value {
    if let (Value::Object(map), Some(docs)) = (&mut schema, docs) {
        map.insert(
            "description".to_string(),
            json!(extract_documentation(&docs, source)),
        );
    }
    schema
}

fn with_schema_extension(path: &Path) -> PathBuf {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    path.with_file_name(format!("{stem}.schema.json"))
}

/// Builds a relative path from one module to another, used as a cross-file
/// `$ref` prefix. Returns an empty string when both are the same module.
fn schema_ref_path(from_module_path: &str, to_module_path: &str) -> String {
    if from_module_path == to_module_path {
        return String::new();
    }

    let mut from_dir = module_path_parts(from_module_path);
    from_dir.pop();

    let to_parts = module_path_parts(to_module_path);
    let common_len = from_dir
        .iter()
        .zip(&to_parts)
        .take_while(|(left, right)| left == right)
        .count();

    let mut relative_parts = vec![".."; from_dir.len().saturating_sub(common_len)];
    relative_parts.extend(to_parts[common_len..].iter().copied());

    let path = relative_parts.join("/");
    let path = if path.starts_with("..") {
        path
    } else {
        format!("./{path}")
    };
    format!("{path}.schema.json")
}

fn module_path_parts(module_path: &str) -> Vec<&str> {
    module_path
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .collect()
}

fn escape_json_pointer_token(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

#[cfg(test)]
mod tests {
    use super::*;
    const FIXTURE_SOURCE: &str = "displayName string /** Name shown to users. */ Active 1 /** The active state. */ u64 symbol match /^[A-Z]+$/";
    use xenomorph_common::lexer::Lexer;
    use xenomorph_common::parser::{
        IntLiteral,
        IntegerRepresentation,
        IntegerSize,
        Parser,
    };
    use xenomorph_common::XenoDiagSeverity;

    fn fixture_generator() -> JsonSchemaGenerator {
        let mut generator = JsonSchemaGenerator::new();
        generator.set_source(FIXTURE_SOURCE);
        generator
    }
    fn empty_context<'ast, 'src>() -> SchemaContext<'ast, 'src> {
        SchemaContext {
            declarations: HashMap::new(),
            substitutions: Vec::new(),
            resolving_specializations: HashSet::new(),
        }
    }

    fn parse(source: &str) -> Vec<Declaration> {
        let tokens = Box::leak(Box::new(
            Lexer::tokenize(Box::leak(source.to_string().into_boxed_str()))
                .expect("JSON Schema fixture should lex"),
        ));
        let (ast, diagnostics) = Parser::parse(tokens, source);
        assert!(
            diagnostics.is_empty(),
            "unexpected diagnostics: {diagnostics:#?}"
        );
        ast
    }

    fn generate_defs(source: &str) -> Map<String, Value> {
        let ast = parse(source);
        let mut generator = JsonSchemaGenerator::new();
        generator.set_source(source);
        generator.type_hierarchy.set_current_module("test");
        generator.type_hierarchy.register_module("test", Vec::new());
        for semantic_type in xenomorph_common::semantic::BUILTIN_TYPES {
            generator.type_hierarchy.insert_semantic_type(semantic_type);
        }
        for declaration in &ast {
            if let Declaration::Type {
                name, generics, ty, ..
            } = declaration
            {
                generator.type_hierarchy.insert_declaration(
                    "test",
                    name.text(source),
                    xenomorph_common::semantic::TypeDeclarationInfo::from_ast(
                        generics.as_deref(),
                        &ty.0,
                        source,
                    ),
                );
            }
        }
        generator.on_before_ast(&ast, &mut Vec::new());
        generator.defs
    }

    #[test]
    fn usetype_and_dict_intersections() {
        let defs = generate_defs(concat!(
            "type Base = { id: string }; ",
            "type Extra = &Base&Dict<string, bool>; ",
            "type Raw = &Base&Dict<string, any> @json_schema::usetype(\"{}\"); ",
            "type Alias = Base @json_schema::usetype(string);",
        ));
        assert_eq!(
            defs["Extra"]["additionalProperties"],
            json!({ "type": "boolean" })
        );
        assert_eq!(defs["Extra"]["required"], json!(["id"]));
        assert_eq!(defs["Raw"], json!({}));
        assert_eq!(defs["Alias"]["type"], json!("string"));
    }

    fn assert_local_refs_resolve(document: &Value, value: &Value) {
        match value {
            Value::Object(map) => {
                if let Some(reference) = map.get("$ref").and_then(Value::as_str) {
                    if let Some(pointer) = reference.strip_prefix('#') {
                        assert!(
                            document.pointer(pointer).is_some(),
                            "unresolved local JSON Schema reference: {reference}"
                        );
                    }
                }
                for value in map.values() {
                    assert_local_refs_resolve(document, value);
                }
            }
            Value::Array(values) => {
                for value in values {
                    assert_local_refs_resolve(document, value);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn sums_dedupe_members_that_map_to_the_same_schema() {
        let defs = generate_defs("type A = |string|f64|decimal|bool;");
        assert_eq!(
            defs["A"]["anyOf"],
            json!([{ "type": "string" }, { "type": "number" }, { "type": "boolean" }])
        );
    }

    #[test]
    fn literal_sets_are_scalar_enums_and_plain_sets_stay_arrays() {
        let defs = generate_defs(
            "type Kind = set [\"a\", \"b\"]; type Small = set<u8> [1, 2]; type Tags = set<string>; type S = { kind: Kind, kinds: Kind[] };",
        );

        assert_eq!(defs["Kind"]["type"], json!("string"));
        assert_eq!(defs["Kind"]["enum"], json!(["a", "b"]));
        assert!(defs["Kind"].get("items").is_none());
        assert_eq!(defs["Small"]["type"], json!("integer"));
        assert_eq!(defs["Small"]["maximum"], json!(255));
        assert_eq!(defs["Small"]["enum"], json!([1, 2]));
        assert_eq!(defs["Tags"]["type"], json!("array"));
        assert_eq!(defs["Tags"]["uniqueItems"], json!(true));
        assert_eq!(
            defs["S"]["properties"]["kind"]["$ref"],
            json!("#/$defs/Kind")
        );
        assert_eq!(
            defs["S"]["properties"]["kinds"]["items"]["$ref"],
            json!("#/$defs/Kind")
        );
    }

    #[test]
    fn struct_utilities_resolve_to_whole_schemas() {
        let defs = generate_defs(
            "type A = { field1: string, field2: i32, field3: ?bool }; type Keys = |\"field1\"|\"field3\"; type B = Pick<A, Keys>;",
        );

        let schema = &defs["B"];
        assert_eq!(schema["type"], json!("object"));
        assert_eq!(schema["properties"]["field1"]["type"], json!("string"));
        assert!(schema["properties"]["field3"]["anyOf"].is_array());
        assert!(schema["properties"].get("field2").is_none());
        assert_eq!(schema["required"], json!(["field1"]));
        assert!(
            schema.get("$ref").is_none(),
            "utilities must not reference a Pick definition"
        );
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

        let schema = fixture_generator().type_decl_to_schema(
            &Some("A user-facing profile.".to_string()),
            "Profile",
            None,
            &ty,
            &mut empty_context(),
        );

        assert_eq!(schema["title"], json!("Profile"));
        assert_eq!(schema["description"], json!("A user-facing profile."));
        assert_eq!(
            schema["properties"]["displayName"]["description"],
            json!("Name shown to users.")
        );
    }

    #[test]
    fn test_numeric_enum_member_docs_are_preserved() {
        let key = xenomorph_common::TokenData::new(47, 53);
        let literal = xenomorph_common::TokenData::new(54, 55);
        let docs = xenomorph_common::TokenData::new(56, 80);
        let variants = vec![(
            key,
            SimpleType::Literal(Literal::Int(IntLiteral {
                value: 1.into(),
                representation: IntegerRepresentation {
                    signed: false,
                    size: IntegerSize::Bits(1),
                },
                token: literal,
                cast: None,
            })),
            Some(docs),
        )];

        let schema = fixture_generator().enum_to_schema(&variants, &mut empty_context());

        assert_eq!(schema["oneOf"][0]["const"], json!(1));
        assert_eq!(
            schema["oneOf"][0]["description"],
            json!("The active state.")
        );
    }

    #[test]
    fn files_use_binary_format_without_base64_encoding_or_unresolved_refs() {
        let defs = generate_defs(concat!(
            "type Upload = file; type Maybe = ?file; type Uploads = file[]; ",
            "type Box<T> = { value: T }; type UploadBox = Box<file>; ",
            "type Request = { upload: file, optional: ?file, uploads: file[] };",
        ));
        let file = json!({ "type": "string", "format": "binary" });
        assert_eq!(builtin_to_schema("file"), Some(file.clone()));
        assert_eq!(defs["Upload"]["format"], "binary");
        assert!(defs["Upload"].get("contentEncoding").is_none());
        assert_eq!(defs["Maybe"]["anyOf"], json!([file, { "type": "null" }]));
        assert_eq!(defs["Uploads"]["items"], file);
        assert_eq!(defs["UploadBox"]["properties"]["value"], file);
        assert_eq!(defs["Request"]["properties"]["upload"], file);
        assert_eq!(defs["Request"]["required"], json!(["upload", "uploads"]));
        let document = json!({ "$defs": defs });
        assert_local_refs_resolve(&document, &document);
    }

    #[test]
    fn test_builtin_string_mapping() {
        assert_eq!(
            builtin_to_schema("string"),
            Some(json!({ "type": "string" }))
        );
        assert_eq!(
            builtin_to_schema("uuid"),
            Some(json!({ "type": "string", "format": "uuid" }))
        );
        assert_eq!(builtin_to_schema("NEVER"), Some(json!(false)));
        assert_eq!(
            builtin_to_schema("bool"),
            Some(json!({ "type": "boolean" }))
        );
        assert_eq!(
            builtin_to_schema("integer"),
            Some(json!({ "type": "integer" }))
        );
        assert_eq!(
            trait_constraint_to_schema("KeyTrait"),
            Some(json!({
                "anyOf": [
                    { "type": "string" },
                    { "type": "number" },
                ]
            }))
        );
    }

    #[test]
    fn generic_dict_uses_its_value_schema_for_additional_properties() {
        let defs = generate_defs("type NamesById = Dict<string, uuid>;");

        assert_eq!(
            defs["NamesById"],
            json!({
                "type": "object",
                "additionalProperties": {
                    "type": "string",
                    "format": "uuid",
                },
                "title": "NamesById",
            })
        );
    }

    #[test]
    fn optional_generic_bounds_retain_their_present_and_null_cases() {
        let defs = generate_defs("type Box<T: ?bool> = { value: T };");
        assert_eq!(
            defs["Box"]["$defs"]["T"]["anyOf"],
            json!([{ "type": "boolean" }, { "type": "null" }])
        );
        assert_eq!(defs["Box"]["$defs"]["T"]["x-xenomorph-constraint"], "?bool");
    }

    #[test]
    fn test_unsigned_integer_bounds() {
        assert_eq!(
            integer_schema("u8"),
            Some(json!({ "type": "integer", "minimum": 0, "maximum": 255 }))
        );
        assert_eq!(
            integer_schema("u16"),
            Some(json!({ "type": "integer", "minimum": 0, "maximum": 65535 }))
        );
    }

    #[test]
    fn test_signed_integer_bounds() {
        assert_eq!(
            integer_schema("i8"),
            Some(json!({ "type": "integer", "minimum": -128, "maximum": 127 }))
        );
    }

    #[test]
    fn test_large_integer_bounds_remain_exact_json_numbers() {
        assert_eq!(
            integer_schema("u64"),
            Some(json!({
                "type": "integer",
                "minimum": 0,
                "maximum": 18446744073709551615_u64,
            }))
        );
        let i128_schema = integer_schema("i128").expect("i128 schema");
        assert_eq!(
            i128_schema["minimum"].to_string(),
            "-170141183460469231731687303715884105728"
        );
        assert_eq!(
            i128_schema["maximum"].to_string(),
            "170141183460469231731687303715884105727"
        );
    }

    #[test]
    fn explicitly_sized_literal_preserves_json_schema_bounds() {
        let value = xenomorph_common::TokenData::new(54, 55);
        let target = xenomorph_common::TokenData::new(81, 84);
        let literal = Literal::Int(IntLiteral {
            value: 1.into(),
            representation: IntegerRepresentation {
                signed: false,
                size: IntegerSize::Bits(64),
            },
            token: value,
            cast: Some(target),
        });

        let schema = literal_to_schema(&literal, FIXTURE_SOURCE);

        assert_eq!(schema["type"], json!("integer"));
        assert_eq!(schema["const"], json!(1));
        assert_eq!(schema["minimum"], json!(0));
        assert_eq!(schema["maximum"].to_string(), "18446744073709551615");
    }

    #[test]
    fn test_unknown_identifier_is_not_builtin() {
        assert_eq!(builtin_to_schema("MyCustomType"), None);
    }

    #[test]
    fn generator_reports_static_types_without_a_schema_mapping() {
        static SYMBOL: xenomorph_common::semantic::XenoType =
            xenomorph_common::semantic::XenoType {
                name: "symbol",
                documentation: None,
                generic_params: None,
                parents: None,
            };
        let symbol = TokenData::new(85, 91);
        let ty = SimpleType::Identifier(symbol, None);
        let mut generator = JsonSchemaGenerator::new();
        generator.set_source(FIXTURE_SOURCE);
        generator.type_hierarchy.insert_semantic_type(&SYMBOL);
        let mut errors = Vec::new();

        generator.on_simple_type(&ty, &mut errors);

        assert_eq!(errors.len(), 1);
        assert_eq!(
            errors[0].message,
            "JSON Schema cannot represent type 'symbol' because it has no native mapping."
        );
        assert_eq!(errors[0].severity, XenoDiagSeverity::Err);
    }

    #[test]
    fn test_regex_source_extraction() {
        assert_eq!(regex_source("/foo.*/i"), "foo.*");
        assert_eq!(regex_source("/^a$/"), "^a$");
    }

    #[test]
    fn deprecated_becomes_metadata_without_changing_validation_or_references() {
        let defs = generate_defs(concat!(
            "/** Use Current instead. */ type Old = string @deprecated(\"Use Current.\"); ",
            "type Current = string; ",
            "type OldRecord = { value: Old } @deprecated; ",
            "type OldNever = NEVER @deprecated; ",
            "type PlainNever = NEVER; ",
            "type OldGeneric<T> = T @deprecated; type Specialized = OldGeneric<string>;",
        ));

        assert_eq!(defs["Old"]["deprecated"], true);
        assert_eq!(defs["Old"]["type"], "string");
        assert_eq!(defs["Old"]["description"], "Use Current instead.");
        assert!(defs["Current"].get("deprecated").is_none());
        assert_eq!(defs["OldRecord"]["deprecated"], true);
        assert_eq!(
            defs["OldRecord"]["properties"]["value"]["$ref"],
            "#/$defs/Old"
        );
        assert_eq!(defs["OldNever"]["deprecated"], true);
        assert_eq!(defs["OldNever"]["allOf"], json!([false]));
        assert_eq!(defs["PlainNever"], false);
        assert_eq!(defs["OldGeneric"]["deprecated"], true);
        assert_eq!(defs["Specialized"]["deprecated"], true);
        assert_eq!(defs["Specialized"]["type"], "string");
    }

    #[test]
    fn multipleof_preserves_integer_and_decimal_increments_exactly() {
        let defs = generate_defs(concat!(
            "type Milliseconds = u32 @multipleof(10); ",
            "type Seconds = f64 @multipleof(0.1); ",
            "type Fine = decimal @multipleof(0.123456789012345678901234567890123456789); ",
            "type Large = bigint @multipleof(184467440737095516160); ",
            "type Timeline = { ",
            "milliseconds: Milliseconds, seconds: Seconds, fine: Fine, large: Large, ",
            "};",
        ));

        assert_eq!(defs["Milliseconds"]["multipleOf"], 10);
        assert_eq!(defs["Seconds"]["multipleOf"].to_string(), "0.1");
        assert_eq!(
            defs["Fine"]["multipleOf"].to_string(),
            "0.123456789012345678901234567890123456789"
        );
        assert_eq!(
            defs["Large"]["multipleOf"].to_string(),
            "184467440737095516160"
        );
        assert_eq!(
            defs["Timeline"]["properties"]["seconds"]["$ref"],
            "#/$defs/Seconds"
        );
        let serialized = serde_json::to_string(&defs).unwrap();
        let restored: Value = serde_json::from_str(&serialized).unwrap();
        assert_eq!(restored, Value::Object(defs));
    }

    #[test]
    fn multipleof_survives_numeric_generic_specialization() {
        let defs = generate_defs(
            "type Step<T: Numeric> = T @multipleof(0.1); type Tenths = Step<decimal>;",
        );

        assert_eq!(defs["Step"]["multipleOf"].to_string(), "0.1");
        assert_eq!(defs["Tenths"]["type"], "number");
        assert_eq!(defs["Tenths"]["multipleOf"].to_string(), "0.1");
    }

    #[test]
    fn test_match_annotation_becomes_pattern() {
        let string_type = xenomorph_common::TokenData::new(12, 18);
        let match_name = xenomorph_common::TokenData::new(92, 97);
        let regex = xenomorph_common::TokenData::new(98, 108);
        let ty = (
            Type::Simple(SimpleType::Identifier(string_type, None)),
            vec![Annotation {
                ident: match_name,
                params: vec![Expr::Regex(regex)],
            }],
        );

        let schema = fixture_generator().anonym_type_to_schema(&ty, &mut empty_context());

        assert_eq!(schema, json!({ "type": "string", "pattern": "^[A-Z]+$" }));
    }

    #[test]
    fn generic_parameters_are_defined_and_all_local_refs_resolve() {
        let defs = generate_defs(
            "type Gt0<T: Numeric> = T @min(1); type BigInt<T: Numeric> = Gt0<T>[] @minlen(1);",
        );
        let document = json!({ "$defs": defs });

        assert_eq!(
            document["$defs"]["Gt0"]["$ref"],
            json!("#/$defs/Gt0/$defs/T")
        );
        assert_eq!(document["$defs"]["Gt0"]["$defs"]["T"]["type"], "number");
        assert_eq!(document["$defs"]["Gt0"]["minimum"], 1);
        assert_eq!(
            document["$defs"]["BigInt"]["items"]["$ref"],
            json!("#/$defs/BigInt/$defs/T")
        );
        assert_eq!(document["$defs"]["BigInt"]["items"]["minimum"], 1);
        assert_eq!(document["$defs"]["BigInt"]["minItems"], 1);
        assert_local_refs_resolve(&document, &document);
    }

    #[test]
    fn concrete_generic_aliases_are_specialized_recursively() {
        let defs = generate_defs(
            "type Gt0<T: Numeric> = T @min(1); type BigInt<T: Numeric> = Gt0<T>[] @minlen(1); type PositiveBytes = BigInt<u8>;",
        );

        assert_eq!(
            defs["PositiveBytes"],
            json!({
                "type": "array",
                "items": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 255,
                },
                "minItems": 1,
                "title": "PositiveBytes",
            })
        );
    }

    #[test]
    fn generic_struct_specialization_substitutes_nested_aliases() {
        let defs = generate_defs(
            "type UserName<T: HasLength> = T @minlen(8); type User<T: HasLength> = { name: UserName<T> }; type SpecializedUser = User<string>;",
        );

        assert_eq!(
            defs["SpecializedUser"]["properties"]["name"],
            json!({ "type": "string", "minLength": 8 })
        );
        assert_eq!(defs["SpecializedUser"]["type"], "object");
    }

    #[test]
    fn test_schema_ref_path_sibling() {
        assert_eq!(
            schema_ref_path("models/user", "models/address"),
            "./address.schema.json"
        );
    }

    #[test]
    fn test_schema_ref_path_parent() {
        assert_eq!(
            schema_ref_path("models/user/profile", "models/address"),
            "../address.schema.json"
        );
    }

    #[test]
    fn test_schema_ref_path_same_module_is_empty() {
        assert_eq!(schema_ref_path("models/user", "models/user"), "");
    }

    #[test]
    fn override_output_folder_clears_existing_target_once_when_enabled() {
        let schema: Value = serde_json::from_str(provide_config_schema()).unwrap();
        assert_eq!(
            schema["properties"]["override_output_folder"]["type"],
            "boolean"
        );

        let root = std::env::temp_dir().join(format!(
            "xenomorph-json-schema-override-{}-{}",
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
            builtin_types: HashSet::new(),
            known_annotations: HashSet::new(),
            type_hierarchy: TypeHierarchy::default(),
            annotations: HashMap::new(),
        };

        let keep_dir = root.join("keep");
        fs::create_dir_all(&keep_dir).unwrap();
        fs::write(keep_dir.join("stale.schema.json"), "{}").unwrap();
        let mut keep_config = Config::default_with_workdir(root.clone());
        keep_config.plugins.config.insert(
            NAME.into(),
            "{ output = 'keep' }".parse::<ConfigValue>().unwrap(),
        );
        let mut generator = configured_generator(&keep_config);
        generator.on_before_module(&make_scope("first"));
        generator.on_after_module(&make_scope("first"));
        assert!(keep_dir.join("stale.schema.json").exists());
        assert!(keep_dir.join("first.schema.json").exists());

        let clean_dir = root.join("clean");
        fs::create_dir_all(clean_dir.join("nested")).unwrap();
        fs::write(clean_dir.join("stale.schema.json"), "{}").unwrap();
        fs::write(clean_dir.join("nested/old.schema.json"), "{}").unwrap();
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
        assert!(!clean_dir.join("stale.schema.json").exists());
        assert!(!clean_dir.join("nested").exists());
        assert!(clean_dir.join("first.schema.json").exists());
        assert!(clean_dir.join("second.schema.json").exists());

        fs::remove_dir_all(&root).unwrap();
    }
}
