use crate::semantic::{
    annotation_names as ann,
    type_names as ty,
};
use std::collections::{
    HashMap,
    HashSet,
};
use std::fmt;
use std::sync::Arc;

use bigdecimal::BigDecimal;
use num_bigint::BigInt;
use serde::{
    Deserialize,
    Serialize,
};

use crate::parser::{
    integer_fits,
    parse_fixed_integer_representation,
    Annotation,
    Expr,
    FloatRepresentation,
    FloatSize,
    IntegerRepresentation,
    IntegerSize,
    Literal,
    SimpleType,
    Type,
};
use crate::utils::extract_documentation;

use super::{
    MetadataGraph,
    OwnedConstraint,
    OwnedTrait,
    OwnedTraitKind,
    XenoTrait,
    XenoType,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenericParameterInfo {
    pub name: String,
    /// A type or trait name, optionally prefixed by `?` for a type bound.
    pub constraint: Option<String>,
    /// Module in which an unqualified type constraint must be resolved.
    pub constraint_scope: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypeDeclarationInfo {
    pub generic_params: Vec<GenericParameterInfo>,
    /// Immediate type parents. Intersections contribute multiple parents.
    pub parents: Vec<OwnedType>,
    /// Complete lifetime-free declaration body used by structural type utilities.
    pub body: OwnedType,
    /// Whether this declaration is a transparent `type Alias = Parent`
    /// declaration whose parent can be substituted at use sites.
    pub transparent_alias: bool,
}

impl TypeDeclarationInfo {
    pub fn from_ast(
        generics: Option<&[(crate::TokenData, Option<crate::TokenData>)]>,
        ty: &Type,
        source: &str,
    ) -> Self {
        Self {
            generic_params: generics
                .unwrap_or(&[])
                .iter()
                .map(|(name, constraint)| GenericParameterInfo {
                    name: name.text(source).to_string(),
                    constraint: constraint.map(|constraint| constraint.text(source).to_string()),
                    constraint_scope: None,
                })
                .collect(),
            parents: type_parents(ty, source),
            body: type_to_owned_type(ty, source),
            transparent_alias: matches!(ty, Type::Simple(_)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclarationAnnotation {
    pub name: String,
    /// All arguments in source order.
    pub arguments: Vec<AnnotationArgument>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AnnotationArgument {
    Type(OwnedType),
    /// The literal as written, including the `/` delimiters.
    Regex(String),
    Annotation(DeclarationAnnotation),
}

impl DeclarationAnnotation {
    /// The argument at `index` when it is a type or literal.
    pub fn type_argument(&self, index: usize) -> Option<&OwnedType> {
        match self.arguments.get(index)? {
            AnnotationArgument::Type(ty) => Some(ty),
            _ => None,
        }
    }
}

pub fn declaration_annotations(
    annotations: &[Annotation],
    source: &str,
) -> Vec<DeclarationAnnotation> {
    annotations
        .iter()
        .map(|annotation| declaration_annotation(annotation, source))
        .collect()
}

fn declaration_annotation(annotation: &Annotation, source: &str) -> DeclarationAnnotation {
    DeclarationAnnotation {
        name: annotation.ident.text(source).to_string(),
        arguments: annotation
            .params
            .iter()
            .map(|param| match param {
                Expr::Type(ty) => AnnotationArgument::Type(type_to_owned_type(ty, source)),
                Expr::Regex(token) => AnnotationArgument::Regex(token.text(source).to_string()),
                Expr::Annotation(nested) => {
                    AnnotationArgument::Annotation(declaration_annotation(nested, source))
                }
            })
            .collect(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnedField {
    pub name: String,
    pub ty: OwnedType,
    pub documentation: Option<String>,
}

/// A struct-shaped type: its fixed fields plus the `Dict<K, V>` members that
/// type any additional keys.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StructShape {
    pub fields: Vec<OwnedField>,
    pub dicts: Vec<OwnedType>,
}

impl StructShape {
    fn into_type(mut self) -> OwnedType {
        if self.fields.is_empty() && !self.dicts.is_empty() {
            return match self.dicts.len() {
                1 => self.dicts.pop().expect("one dict"),
                _ => OwnedType::Intersection(self.dicts),
            };
        }
        let fields = OwnedType::Struct(self.fields);
        match self.dicts.is_empty() {
            true => fields,
            false => OwnedType::Intersection(std::iter::once(fields).chain(self.dicts).collect()),
        }
    }

    fn merge(&mut self, other: StructShape) {
        merge_struct_fields(&mut self.fields, other.fields);
        for dict in other.dicts {
            if !self.dicts.contains(&dict) {
                self.dicts.push(dict);
            }
        }
    }

    /// The type of a key not among the fixed fields, when a `Dict` allows it.
    pub fn extra_value_type(&self) -> Option<OwnedType> {
        let mut values = self
            .dicts
            .iter()
            .filter_map(|dict| dict_arguments(dict).map(|(_, value)| value.clone()))
            .collect::<Vec<_>>();
        match values.len() {
            0 => None,
            1 => values.pop(),
            _ => Some(OwnedType::Intersection(values)),
        }
    }
}

pub fn dict_arguments(ty: &OwnedType) -> Option<(&OwnedType, &OwnedType)> {
    match ty {
        OwnedType::Named { name, arguments }
        | OwnedType::Qualified {
            module_path: None,
            name,
            arguments,
        } if name == ty::DICT => match arguments.as_slice() {
            [key, value] => Some((key, value)),
            _ => None,
        },
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OwnedLiteral {
    Integer {
        #[serde(with = "xenomorph_plugin_api::numbers::integer")]
        value: BigInt,
        #[serde(with = "super::metadata::IntegerRepresentationDef")]
        representation: IntegerRepresentation,
        cast: Option<String>,
    },
    Float {
        #[serde(with = "xenomorph_plugin_api::numbers::decimal")]
        value: BigDecimal,
        #[serde(with = "super::metadata::FloatRepresentationDef")]
        representation: FloatRepresentation,
        cast: Option<String>,
    },
    String(String),
    Boolean(bool),
}

impl OwnedLiteral {
    pub fn semantic_type_name(&self) -> &str {
        match self {
            Self::Integer { cast, .. } => cast.as_deref().unwrap_or(ty::INTEGER),
            Self::Float { cast, .. } => cast.as_deref().unwrap_or(ty::NUMBER),
            Self::String(_) => ty::STRING,
            Self::Boolean(_) => ty::BOOL,
        }
    }

    pub fn display_name(&self) -> String {
        match self {
            Self::Integer { value, cast, .. } => cast
                .as_deref()
                .map(|cast| format!("{value} as {cast}"))
                .unwrap_or_else(|| value.to_string()),
            Self::Float { value, cast, .. } => cast
                .as_deref()
                .map(|cast| format!("{value} as {cast}"))
                .unwrap_or_else(|| value.to_string()),
            Self::String(value) => format!("\"{value}\""),
            Self::Boolean(value) => value.to_string(),
        }
    }

    /// The narrowest builtin type that can hold this constant, e.g. `1` is
    /// `u4` and `1.0` is `f32`. Explicit casts win.
    pub fn narrowest_type_name(&self) -> String {
        match self {
            Self::Integer {
                representation,
                cast,
                ..
            } => cast
                .clone()
                .unwrap_or_else(|| narrowest_integer_type(*representation).to_string()),
            Self::Float {
                representation,
                cast,
                ..
            } => cast.clone().unwrap_or_else(|| {
                match representation.size {
                    FloatSize::F32 => ty::F32,
                    FloatSize::F64 => ty::F64,
                    FloatSize::Decimal => ty::DECIMAL,
                }
                .to_string()
            }),
            Self::String(_) => ty::STRING.to_string(),
            Self::Boolean(_) => ty::BOOL.to_string(),
        }
    }

    /// Compares runtime constant values while ignoring source casts and
    /// storage representations. Numerically equal integers and decimals are
    /// the same set value.
    pub fn same_constant_value(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Integer { value: left, .. }, Self::Integer { value: right, .. }) => {
                left == right
            }
            (Self::Float { value: left, .. }, Self::Float { value: right, .. }) => left == right,
            (Self::Integer { value: left, .. }, Self::Float { value: right, .. }) => left
                .to_string()
                .parse::<BigDecimal>()
                .is_ok_and(|left| left == *right),
            (Self::Float { value: left, .. }, Self::Integer { value: right, .. }) => right
                .to_string()
                .parse::<BigDecimal>()
                .is_ok_and(|right| *left == right),
            (Self::String(left), Self::String(right)) => left == right,
            (Self::Boolean(left), Self::Boolean(right)) => left == right,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnedSet {
    pub element_type: Box<OwnedType>,
}

/// One literal of an expanded literal sum.
#[derive(Debug, Clone, PartialEq)]
pub struct LiteralMember {
    pub value: OwnedLiteral,
    /// `(module_path, name)` of the declaration that spells the literal;
    /// `None` when it is spelled in the inspected expression itself.
    pub declaration: Option<(Option<String>, String)>,
    /// Index of the spelling member within that sum.
    pub index: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OwnedType {
    Named {
        name: String,
        arguments: Vec<OwnedType>,
    },
    Qualified {
        module_path: Option<String>,
        name: String,
        arguments: Vec<OwnedType>,
    },
    Array(Box<OwnedType>),
    Optional(Box<OwnedType>),
    Literal(OwnedLiteral),
    Tuple(Vec<OwnedType>),
    Set(OwnedSet),
    Struct(Vec<OwnedField>),
    Enum(Vec<OwnedField>),
    Sum(Vec<OwnedType>),
    Intersection(Vec<OwnedType>),
    /// A generic parameter as used while validating its declaration body.
    Generic {
        name: String,
        constraint: Option<String>,
        constraint_scope: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeEvaluationError {
    UnknownStructKey {
        utility: &'static str,
        key: String,
        target: String,
    },
}

impl fmt::Display for TypeEvaluationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownStructKey {
                utility,
                key,
                target,
            } => write!(
                formatter,
                "Type utility '{utility}' cannot select unknown field '{key}' from '{target}'."
            ),
        }
    }
}

impl std::error::Error for TypeEvaluationError {}

impl OwnedType {
    pub fn named(name: impl Into<String>) -> Self {
        Self::Named {
            name: name.into(),
            arguments: Vec::new(),
        }
    }

    pub fn display_name(&self) -> String {
        match self {
            Self::Named { name, arguments } if arguments.is_empty() => name.clone(),
            Self::Named { name, arguments } => format!(
                "{}<{}>",
                name,
                arguments
                    .iter()
                    .map(OwnedType::display_name)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Self::Qualified {
                module_path,
                name,
                arguments,
            } if arguments.is_empty() => module_path
                .as_deref()
                .map(|module_path| format!("{module_path}::{name}"))
                .unwrap_or_else(|| name.clone()),
            Self::Qualified {
                module_path,
                name,
                arguments,
            } => format!(
                "{}<{}>",
                module_path
                    .as_deref()
                    .map(|module_path| format!("{module_path}::{name}"))
                    .unwrap_or_else(|| name.clone()),
                arguments
                    .iter()
                    .map(OwnedType::display_name)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Self::Array(inner) => format!("{}[]", inner.display_name()),
            Self::Optional(inner) => format!("?{}", inner.display_name()),
            Self::Literal(literal) => literal.display_name(),
            Self::Tuple(items) => format!(
                "[{}]",
                items
                    .iter()
                    .map(OwnedType::display_name)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Self::Set(set) => format!("set<{}>", set.element_type.display_name()),
            Self::Struct(fields) if fields.is_empty() => "{}".to_string(),
            Self::Struct(fields) => format!(
                "{{ {} }}",
                fields
                    .iter()
                    .map(|field| format!("{}: {}", field.name, field.ty.display_name()))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Self::Enum(variants) => format!(
                "enum {{ {} }}",
                variants
                    .iter()
                    .map(|variant| format!("{}: {}", variant.name, variant.ty.display_name()))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Self::Sum(items) => items
                .iter()
                .map(OwnedType::display_name)
                .collect::<Vec<_>>()
                .join(" | "),
            Self::Intersection(items) => items
                .iter()
                .map(OwnedType::display_name)
                .collect::<Vec<_>>()
                .join(" & "),
            Self::Generic { name, .. } => name.clone(),
        }
    }
}

/// One node in the runtime hierarchy. Static builtin/plugin types and loaded
/// source declarations use the same representation after pass one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypeDefinition {
    pub name: String,
    /// `None` for builtin/plugin types, otherwise the declaring module path.
    pub module_path: Option<String>,
    pub generic_params: Vec<GenericParameterInfo>,
    pub parents: Vec<OwnedType>,
    /// Source declaration body. Static semantic types do not have one.
    pub body: Option<OwnedType>,
    pub traits: Vec<String>,
    pub documentation: Option<String>,
    /// Source-level simple aliases are transparent to target generators.
    pub transparent_alias: bool,
    #[serde(default)]
    pub annotations: Vec<DeclarationAnnotation>,
}

impl TypeDefinition {
    /// The argument of the declaration's `@{namespace}::usetype(...)`.
    pub fn use_type(&self, namespace: &str) -> Option<&OwnedType> {
        let name = format!("{namespace}::{}", ann::USETYPE);
        self.annotations
            .iter()
            .find(|annotation| annotation.name == name)?
            .type_argument(0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct TypeKey {
    module_path: Option<String>,
    name: String,
}

#[derive(Debug, Clone)]
enum SemanticDomain {
    /// The type can inhabit any domain, or its domain cannot be proven.
    Unknown,
    /// Known runtime domains. An empty set is the bottom type.
    Known(HashSet<String>),
}

impl SemanticDomain {
    fn union(self, other: Self) -> Self {
        match (self, other) {
            (Self::Unknown, _) | (_, Self::Unknown) => Self::Unknown,
            (Self::Known(mut left), Self::Known(right)) => {
                left.extend(right);
                Self::Known(left)
            }
        }
    }

    fn intersection(self, other: Self) -> Self {
        match (self, other) {
            (Self::Unknown, domain) | (domain, Self::Unknown) => domain,
            (Self::Known(mut left), Self::Known(right)) => {
                left.retain(|domain| right.contains(domain));
                Self::Known(left)
            }
        }
    }

    fn is_disjoint_from(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Known(domains), _) | (_, Self::Known(domains)) if domains.is_empty() => true,
            (Self::Known(left), Self::Known(right)) => left.is_disjoint(right),
            (Self::Unknown, _) | (_, Self::Unknown) => false,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TypeHierarchy {
    #[serde(with = "type_definition_map")]
    types: Arc<HashMap<TypeKey, Arc<TypeDefinition>>>,
    #[serde(with = "arc_named_map")]
    traits: Arc<HashMap<String, OwnedTrait>>,
    module_imports: Arc<HashMap<String, Vec<String>>>,
    #[serde(default)]
    module_bindings: Arc<HashMap<String, HashMap<String, Vec<String>>>>,
    current_module: Option<String>,
    /// Declarations not exported and referenced only as intersection members.
    #[serde(default)]
    intersection_only: Arc<HashSet<(String, String)>>,
}

mod arc_named_map {
    use super::*;
    pub fn serialize<S: serde::Serializer>(
        map: &Arc<HashMap<String, OwnedTrait>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        super::super::metadata::unique_named_map::serialize(map, serializer)
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Arc<HashMap<String, OwnedTrait>>, D::Error> {
        super::super::metadata::unique_named_map::deserialize(deserializer).map(Arc::new)
    }
}
mod type_definition_map {
    use super::*;

    pub fn serialize<S: serde::Serializer>(
        types: &Arc<HashMap<TypeKey, Arc<TypeDefinition>>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        types.values().collect::<Vec<_>>().serialize(serializer)
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Arc<HashMap<TypeKey, Arc<TypeDefinition>>>, D::Error> {
        let definitions = Vec::<TypeDefinition>::deserialize(deserializer)?;
        let mut types = HashMap::new();
        for definition in definitions {
            let key = TypeKey {
                module_path: definition.module_path.clone(),
                name: definition.name.clone(),
            };
            if types.insert(key, Arc::new(definition)).is_some() {
                return Err(serde::de::Error::custom(
                    "Duplicate type identity in hierarchy",
                ));
            }
        }
        Ok(Arc::new(types))
    }
}

impl TypeHierarchy {
    pub(crate) fn current_module(&self) -> Option<&str> {
        self.current_module.as_deref()
    }

    pub fn validate_metadata(&self) -> Result<(), String> {
        MetadataGraph {
            traits: (*self.traits).clone(),
            ..MetadataGraph::default()
        }
        .validate()?;
        for (key, definition) in self.types.iter() {
            super::metadata::validate_identity(&key.name, &definition.name)?;
            if key.module_path != definition.module_path {
                return Err(format!(
                    "Type '{}' has inconsistent module identity",
                    definition.name
                ));
            }
            if key.module_path.is_some() {
                continue;
            }
            if definition.body.is_some() || definition.transparent_alias {
                return Err(format!(
                    "Global metadata type '{}' has a source declaration body",
                    definition.name
                ));
            }
            super::metadata::validate_parameter_names(
                definition
                    .generic_params
                    .iter()
                    .map(|parameter| parameter.name.as_str()),
                &definition.name,
            )?;
            for parameter in &definition.generic_params {
                if let Some(constraint) = &parameter.constraint {
                    if constraint.trim().is_empty()
                        || (!self.has_trait(constraint)
                            && self.get_type_in(None, constraint).is_none())
                    {
                        return Err(format!(
                            "Metadata references missing constraint '{constraint}'"
                        ));
                    }
                }
                if parameter.constraint_scope.is_some() {
                    return Err(format!(
                        "Global metadata type '{}' has a module-scoped constraint",
                        definition.name
                    ));
                }
            }
            let mut parents = HashSet::new();
            for parent in &definition.parents {
                let name = match parent {
                    OwnedType::Named { name, arguments } if arguments.is_empty() => name,
                    _ => {
                        return Err(format!(
                            "Global metadata type '{}' has an invalid parent",
                            definition.name
                        ))
                    }
                };
                if !parents.insert(name) || self.get_type_in(None, name).is_none() {
                    return Err(format!(
                        "Global metadata type '{}' has a repeated or missing parent '{name}'",
                        definition.name
                    ));
                }
            }
            let mut traits = HashSet::new();
            for descriptor in &definition.traits {
                if !traits.insert(descriptor) || !self.has_trait(descriptor) {
                    return Err(format!(
                        "Global metadata type '{}' has a repeated or missing trait '{descriptor}'",
                        definition.name
                    ));
                }
            }
        }
        Ok(())
    }

    pub fn set_current_module(&mut self, module_path: impl Into<String>) {
        self.current_module = Some(module_path.into());
    }

    pub fn register_module(&mut self, module_path: impl Into<String>, imports: Vec<String>) {
        Arc::make_mut(&mut self.module_imports).insert(module_path.into(), imports);
    }

    pub fn register_bindings(&mut self, module: String, bindings: HashMap<String, Vec<String>>) {
        self.register_module(module.clone(), bindings.keys().cloned().collect());
        Arc::make_mut(&mut self.module_bindings).insert(module, bindings);
    }

    pub fn retain_declarations(&mut self, reachable: &HashSet<(String, String)>) {
        Arc::make_mut(&mut self.types).retain(|key, _| {
            key.module_path
                .as_ref()
                .is_none_or(|module| reachable.contains(&(module.clone(), key.name.clone())))
        });
        for bindings in Arc::make_mut(&mut self.module_bindings).values_mut() {
            for (module, names) in bindings.iter_mut() {
                names.retain(|name| reachable.contains(&(module.clone(), name.clone())));
            }
            bindings.retain(|_, names| !names.is_empty());
        }
        for (module, imports) in Arc::make_mut(&mut self.module_imports).iter_mut() {
            if let Some(bindings) = self.module_bindings.get(module) {
                imports.retain(|import| bindings.contains_key(import));
            }
        }
    }

    pub fn insert_trait(&mut self, xeno_trait: &XenoTrait) {
        self.insert_metadata(&MetadataGraph::from_all_descriptors(
            &[],
            &[xeno_trait],
            &[],
        ))
        .expect("consistent trait descriptors");
    }

    pub fn insert_semantic_type(&mut self, semantic_type: &XenoType) {
        self.insert_metadata(&MetadataGraph::from_descriptors(&[semantic_type], &[]))
            .expect("consistent type descriptors");
    }

    /// Copies a complete, name-linked graph. No descriptor or DLL memory is retained.
    pub fn insert_metadata(&mut self, metadata: &MetadataGraph) -> Result<(), String> {
        let mut candidate = self.clone();
        candidate.copy_metadata(metadata)?;
        candidate.validate_metadata()?;
        *self = candidate;
        Ok(())
    }

    fn copy_metadata(&mut self, metadata: &MetadataGraph) -> Result<(), String> {
        for (key, descriptor) in &metadata.traits {
            super::metadata::validate_identity(key, &descriptor.name)?;
            if self
                .traits
                .get(key)
                .is_some_and(|existing| existing != descriptor)
            {
                return Err(format!("Duplicate metadata trait '{key}'"));
            }
        }
        Arc::make_mut(&mut self.traits).extend(metadata.traits.clone());
        for (key, descriptor) in &metadata.types {
            super::metadata::validate_identity(key, &descriptor.name)?;
        }
        for semantic_type in metadata.types.values() {
            let parents = semantic_type
                .parents
                .iter()
                .filter_map(|parent| match parent {
                    OwnedConstraint::Type(name) => Some(OwnedType::named(name)),
                    OwnedConstraint::Trait(_) | OwnedConstraint::Target => None,
                })
                .collect();
            let traits = semantic_type
                .parents
                .iter()
                .filter_map(|parent| match parent {
                    OwnedConstraint::Trait(name) => Some(name.clone()),
                    OwnedConstraint::Type(_) | OwnedConstraint::Target => None,
                })
                .collect();
            let generic_params = semantic_type
                .generic_params
                .iter()
                .map(|parameter| GenericParameterInfo {
                    name: parameter.name.clone(),
                    constraint: parameter
                        .constraint
                        .as_ref()
                        .map(|constraint| constraint.name().to_string()),
                    constraint_scope: None,
                })
                .collect();
            let key = TypeKey {
                module_path: None,
                name: semantic_type.name.to_string(),
            };
            let definition = Arc::new(TypeDefinition {
                name: semantic_type.name.to_string(),
                module_path: None,
                generic_params,
                parents,
                body: None,
                traits,
                documentation: semantic_type.documentation.clone(),
                transparent_alias: false,
                annotations: Vec::new(),
            });
            if self
                .types
                .get(&key)
                .is_some_and(|existing| existing != &definition)
            {
                return Err(format!("Duplicate metadata type '{}'", key.name));
            }
            Arc::make_mut(&mut self.types).insert(key, definition);
        }
        Ok(())
    }

    pub fn insert_declaration(
        &mut self,
        module_path: impl Into<String>,
        name: impl Into<String>,
        declaration: TypeDeclarationInfo,
    ) {
        let module_path = module_path.into();
        let name = name.into();
        let body = declaration.body;
        let generic_params = declaration
            .generic_params
            .into_iter()
            .map(|mut parameter| {
                parameter.constraint_scope = Some(module_path.clone());
                parameter
            })
            .collect();
        Arc::make_mut(&mut self.types).insert(
            TypeKey {
                module_path: Some(module_path.clone()),
                name: name.clone(),
            },
            Arc::new(TypeDefinition {
                name,
                module_path: Some(module_path),
                generic_params,
                parents: declaration.parents,
                body: Some(body),
                traits: Vec::new(),
                documentation: None,
                transparent_alias: declaration.transparent_alias,
                annotations: Vec::new(),
            }),
        );
    }

    pub fn set_declaration_annotations(
        &mut self,
        module_path: &str,
        name: &str,
        annotations: Vec<DeclarationAnnotation>,
    ) {
        let key = TypeKey {
            module_path: Some(module_path.to_string()),
            name: name.to_string(),
        };
        if let Some(definition) = Arc::make_mut(&mut self.types).get_mut(&key) {
            Arc::make_mut(definition).annotations = annotations;
        }
    }

    /// The nearest annotation on a type's alias chain, preserving generic
    /// arguments and resolving each body in its declaring module.
    pub fn type_annotation(&self, ty: &OwnedType, name: &str) -> Option<&DeclarationAnnotation> {
        self.type_annotation_any(ty, &[name])
    }

    /// The nearest annotation matching any name on a type's alias chain.
    /// Within one declaration, the first matching annotation wins.
    pub fn type_annotation_any(
        &self,
        ty: &OwnedType,
        names: &[&str],
    ) -> Option<&DeclarationAnnotation> {
        fn visit<'a>(
            hierarchy: &'a TypeHierarchy,
            ty: &OwnedType,
            names: &[&str],
            context: Option<&str>,
            depth: usize,
        ) -> Option<&'a DeclarationAnnotation> {
            if depth > 32 {
                return None;
            }
            let (definition, arguments) = match ty {
                OwnedType::Optional(inner) => {
                    return visit(hierarchy, inner, names, context, depth + 1);
                }
                OwnedType::Named { name, arguments } => {
                    (hierarchy.get_type_from(context, name)?, arguments)
                }
                OwnedType::Qualified {
                    module_path,
                    name,
                    arguments,
                } => (
                    hierarchy.get_type_in(module_path.as_deref(), name)?,
                    arguments,
                ),
                _ => return None,
            };
            definition
                .annotations
                .iter()
                .find(|annotation| names.contains(&annotation.name.as_str()))
                .or_else(|| {
                    let arguments: Vec<_> = arguments
                        .iter()
                        .map(|argument| hierarchy.qualify_type(argument, context))
                        .collect();
                    let substitutions = definition
                        .generic_params
                        .iter()
                        .zip(&arguments)
                        .map(|(parameter, argument)| (parameter.name.as_str(), argument))
                        .collect();
                    let body = substitute_owned_type(definition.body.as_ref()?, &substitutions);
                    visit(
                        hierarchy,
                        &body,
                        names,
                        definition.module_path.as_deref(),
                        depth + 1,
                    )
                })
        }
        visit(self, ty, names, self.current_module.as_deref(), 0)
    }

    pub fn remove_module(&mut self, module: &str) {
        Arc::make_mut(&mut self.types).retain(|key, _| key.module_path.as_deref() != Some(module));
        Arc::make_mut(&mut self.module_imports).remove(module);
        Arc::make_mut(&mut self.module_bindings).remove(module);
    }

    /// Retains canonical definitions for declarations that survived an edit.
    pub fn retain_module_declarations(&mut self, module: &str, names: &HashSet<String>) {
        Arc::make_mut(&mut self.types).retain(|key, _| {
            key.module_path.as_deref() != Some(module) || names.contains(&key.name)
        });
    }

    pub fn get_type(&self, name: &str) -> Option<&TypeDefinition> {
        self.resolve_type(name, self.current_module.as_deref())
    }

    pub fn get_type_in(&self, module_path: Option<&str>, name: &str) -> Option<&TypeDefinition> {
        self.types
            .get(&TypeKey {
                module_path: module_path.map(str::to_string),
                name: name.to_string(),
            })
            .map(Arc::as_ref)
    }

    /// Resolves `name` as it is written inside `module_path`: a local
    /// declaration first, then the module's imports, then semantic types.
    pub fn get_type_from(&self, module_path: Option<&str>, name: &str) -> Option<&TypeDefinition> {
        self.resolve_type(name, module_path)
    }

    /// Every source declaration in the hierarchy, across all modules, in no
    /// particular order.
    pub fn declarations(&self) -> impl Iterator<Item = &TypeDefinition> {
        self.types
            .values()
            .filter(|definition| definition.module_path.is_some())
            .map(Arc::as_ref)
    }

    pub fn set_intersection_only(&mut self, declarations: Arc<HashSet<(String, String)>>) {
        self.intersection_only = declarations;
    }

    /// Whether a generator can omit `definition` because it is not exported,
    /// is referenced only as an intersection member, and every intersection
    /// listing it satisfies `flattens` (the generator copies its fields).
    pub fn is_flattened_member(
        &self,
        definition: &TypeDefinition,
        flattens: impl Fn(&TypeDefinition) -> bool,
    ) -> bool {
        let Some(module_path) = &definition.module_path else {
            return false;
        };
        if !self
            .intersection_only
            .contains(&(module_path.clone(), definition.name.clone()))
        {
            return false;
        }
        self.declarations().all(|owner| {
            let Some(OwnedType::Intersection(members)) = &owner.body else {
                return true;
            };
            let context = owner.module_path.as_deref();
            let lists_definition = members.iter().any(|member| {
                let resolved = match member {
                    OwnedType::Named { name, .. } => self.get_type_from(context, name),
                    OwnedType::Qualified {
                        module_path, name, ..
                    } => self.get_type_in(module_path.as_deref(), name),
                    _ => None,
                };
                resolved.is_some_and(|resolved| {
                    resolved.module_path == definition.module_path
                        && resolved.name == definition.name
                })
            });
            !lists_definition || flattens(owner)
        })
    }

    pub fn get_trait(&self, name: &str) -> Option<&OwnedTrait> {
        self.traits.get(name)
    }

    pub fn trait_is_or_inherits(&self, candidate: &str, target: &str) -> bool {
        fn visit(
            hierarchy: &TypeHierarchy,
            candidate: &str,
            target: &str,
            visited: &mut HashSet<String>,
        ) -> bool {
            if candidate == target {
                return true;
            }
            if !visited.insert(candidate.to_string()) {
                return false;
            }
            hierarchy.get_trait(candidate).is_some_and(|descriptor| {
                descriptor
                    .parents
                    .iter()
                    .any(|parent| visit(hierarchy, parent, target, visited))
            })
        }
        visit(self, candidate, target, &mut HashSet::new())
    }

    pub fn has_type(&self, name: &str) -> bool {
        self.get_type(name).is_some()
    }

    pub fn has_trait(&self, name: &str) -> bool {
        self.traits.contains_key(name)
    }

    pub fn generic_parameters(&self, name: &str) -> Option<Vec<GenericParameterInfo>> {
        self.types
            .get(&self.resolve_key(name, self.current_module.as_deref())?)
            .map(|definition| definition.generic_params.clone())
    }

    /// Evaluates transparent aliases and built-in type utilities into a shared,
    /// target-independent type expression. Concrete source declarations remain
    /// named unless a utility needs to inspect their structural body.
    pub fn evaluate_type(&self, candidate: &OwnedType) -> Result<OwnedType, TypeEvaluationError> {
        self.evaluate_type_inner(
            candidate,
            self.current_module.as_deref(),
            &mut HashSet::new(),
        )
    }

    fn evaluate_type_inner(
        &self,
        candidate: &OwnedType,
        context: Option<&str>,
        resolving: &mut HashSet<String>,
    ) -> Result<OwnedType, TypeEvaluationError> {
        match candidate {
            OwnedType::Named { name, arguments } => {
                self.evaluate_named_type(name, arguments, context, None, resolving)
            }
            OwnedType::Qualified {
                module_path,
                name,
                arguments,
            } => self.evaluate_named_type(
                name,
                arguments,
                context,
                Some(module_path.clone()),
                resolving,
            ),
            OwnedType::Array(inner) => Ok(OwnedType::Array(Box::new(
                self.evaluate_type_inner(inner, context, resolving)?,
            ))),
            OwnedType::Optional(inner) => Ok(optional_type(
                self.evaluate_type_inner(inner, context, resolving)?,
            )),
            OwnedType::Tuple(items) => Ok(OwnedType::Tuple(
                items
                    .iter()
                    .map(|item| self.evaluate_type_inner(item, context, resolving))
                    .collect::<Result<_, _>>()?,
            )),
            OwnedType::Set(set) => Ok(OwnedType::Set(OwnedSet {
                element_type: Box::new(self.evaluate_type_inner(
                    &set.element_type,
                    context,
                    resolving,
                )?),
            })),
            OwnedType::Struct(fields) => Ok(OwnedType::Struct(
                fields
                    .iter()
                    .map(|field| {
                        Ok(OwnedField {
                            name: field.name.clone(),
                            ty: self.evaluate_type_inner(&field.ty, context, resolving)?,
                            documentation: field.documentation.clone(),
                        })
                    })
                    .collect::<Result<_, TypeEvaluationError>>()?,
            )),
            OwnedType::Enum(variants) => Ok(OwnedType::Enum(
                variants
                    .iter()
                    .map(|variant| {
                        Ok(OwnedField {
                            name: variant.name.clone(),
                            ty: self.evaluate_type_inner(&variant.ty, context, resolving)?,
                            documentation: variant.documentation.clone(),
                        })
                    })
                    .collect::<Result<_, TypeEvaluationError>>()?,
            )),
            OwnedType::Sum(items) => Ok(OwnedType::Sum(
                items
                    .iter()
                    .map(|item| self.evaluate_type_inner(item, context, resolving))
                    .collect::<Result<_, _>>()?,
            )),
            OwnedType::Intersection(items) => {
                let items = items
                    .iter()
                    .map(|item| self.evaluate_type_inner(item, context, resolving))
                    .collect::<Result<Vec<_>, _>>()?;
                if self.intersection_is_never_in(&items, context) {
                    Ok(OwnedType::named(ty::NEVER))
                } else {
                    Ok(OwnedType::Intersection(items))
                }
            }
            OwnedType::Literal(_) | OwnedType::Generic { .. } => Ok(candidate.clone()),
        }
    }

    fn evaluate_named_type(
        &self,
        name: &str,
        arguments: &[OwnedType],
        argument_context: Option<&str>,
        explicit_module: Option<Option<String>>,
        resolving: &mut HashSet<String>,
    ) -> Result<OwnedType, TypeEvaluationError> {
        let key = explicit_module.map_or_else(
            || self.resolve_key(name, argument_context),
            |module_path| {
                Some(TypeKey {
                    module_path,
                    name: name.to_string(),
                })
            },
        );
        let evaluated_arguments = arguments
            .iter()
            .map(|argument| self.evaluate_type_inner(argument, argument_context, resolving))
            .collect::<Result<Vec<_>, _>>()?;
        let Some(key) = key else {
            return Ok(OwnedType::Named {
                name: name.to_string(),
                arguments: evaluated_arguments,
            });
        };

        if key.module_path.is_none() {
            if let Some(evaluated) = self.evaluate_utility(
                key.name.as_str(),
                &evaluated_arguments,
                argument_context,
                resolving,
            )? {
                return Ok(evaluated);
            }
        }

        let Some(definition) = self.types.get(&key) else {
            return Ok(OwnedType::Qualified {
                module_path: key.module_path,
                name: key.name,
                arguments: evaluated_arguments,
            });
        };
        if matches!(definition.body, Some(OwnedType::Intersection(_))) {
            let substitutions = definition
                .generic_params
                .iter()
                .zip(&evaluated_arguments)
                .map(|(parameter, argument)| (parameter.name.as_str(), argument))
                .collect::<HashMap<_, _>>();
            if let Some(OwnedType::Intersection(items)) = definition
                .body
                .as_ref()
                .map(|body| substitute_owned_type(body, &substitutions))
            {
                if self.intersection_is_never_in(&items, definition.module_path.as_deref()) {
                    return Ok(OwnedType::named(ty::NEVER));
                }
            }
        }
        if definition.transparent_alias {
            let visit_key = format!(
                "{:?}:{}<{}>",
                key.module_path,
                key.name,
                evaluated_arguments
                    .iter()
                    .map(OwnedType::display_name)
                    .collect::<Vec<_>>()
                    .join(",")
            );
            if resolving.insert(visit_key.clone()) {
                let substitutions = definition
                    .generic_params
                    .iter()
                    .zip(&evaluated_arguments)
                    .map(|(parameter, argument)| (parameter.name.as_str(), argument))
                    .collect::<HashMap<_, _>>();
                let expanded = definition.body.as_ref().map(|body| {
                    let body = substitute_owned_type(body, &substitutions);
                    self.evaluate_type_inner(&body, definition.module_path.as_deref(), resolving)
                });
                resolving.remove(&visit_key);
                if let Some(expanded) = expanded {
                    return expanded;
                }
            }
        }

        if key.module_path.is_none() {
            Ok(OwnedType::Named {
                name: key.name,
                arguments: evaluated_arguments,
            })
        } else {
            Ok(OwnedType::Qualified {
                module_path: key.module_path,
                name: key.name,
                arguments: evaluated_arguments,
            })
        }
    }

    fn evaluate_utility(
        &self,
        name: &str,
        arguments: &[OwnedType],
        context: Option<&str>,
        resolving: &mut HashSet<String>,
    ) -> Result<Option<OwnedType>, TypeEvaluationError> {
        let result = match (name, arguments) {
            (ty::REQUIRED, [inner]) => required_type(inner.clone()),
            (ty::KEYOF, [target]) => {
                let Some(variants) = self.resolve_struct_variants(target, context, resolving)?
                else {
                    return Ok(None);
                };
                let common = common_struct_shape(variants);
                let mut keys = common
                    .fields
                    .into_iter()
                    .map(|field| OwnedType::Literal(OwnedLiteral::String(field.name)))
                    .collect::<Vec<_>>();
                for (key, _) in common.dicts.iter().filter_map(dict_arguments) {
                    if !keys.contains(key) {
                        keys.push(key.clone());
                    }
                }
                OwnedType::Sum(keys)
            }
            (ty::PICK, [target, keys]) => {
                let Some(variants) = self.resolve_struct_variants(target, context, resolving)?
                else {
                    return Ok(None);
                };
                let Some(keys) = self.resolve_string_literal_sum(keys, context, resolving)? else {
                    return Ok(None);
                };
                let common = common_struct_shape(variants);
                let extra = common.extra_value_type();
                if extra.is_none() {
                    validate_struct_keys(ty::PICK, target, &common.fields, &keys)?;
                }
                OwnedType::Struct(
                    keys.iter()
                        .filter_map(|key| {
                            common
                                .fields
                                .iter()
                                .find(|field| &field.name == key)
                                .cloned()
                                .or_else(|| {
                                    Some(OwnedField {
                                        name: key.clone(),
                                        ty: extra.clone()?,
                                        documentation: None,
                                    })
                                })
                        })
                        .collect(),
                )
            }
            (ty::OMIT, [target, keys]) => {
                let Some(variants) = self.resolve_struct_variants(target, context, resolving)?
                else {
                    return Ok(None);
                };
                let Some(keys) = self.resolve_string_literal_sum(keys, context, resolving)? else {
                    return Ok(None);
                };
                if variants.iter().all(|variant| variant.dicts.is_empty()) {
                    let all_fields = variants
                        .iter()
                        .flat_map(|variant| variant.fields.iter().cloned())
                        .collect::<Vec<_>>();
                    validate_struct_keys(ty::OMIT, target, &all_fields, &keys)?;
                }
                let mut common = common_struct_shape(variants);
                common
                    .fields
                    .retain(|field| !keys.iter().any(|key| key == &field.name));
                common.into_type()
            }
            (ty::PARTIAL, [target]) => {
                let Some(variants) = self.resolve_struct_variants(target, context, resolving)?
                else {
                    return Ok(None);
                };
                map_struct_variants(variants, optional_type)
            }
            (ty::COMPLETE, [target]) => {
                let Some(variants) = self.resolve_struct_variants(target, context, resolving)?
                else {
                    return Ok(None);
                };
                map_struct_variants(variants, required_type)
            }
            _ => return Ok(None),
        };
        Ok(Some(result))
    }

    /// The struct alternatives of a struct-shaped type: one for a struct, a
    /// `Dict` or an intersection of those, several for a sum of struct-shaped
    /// members.
    fn resolve_struct_variants(
        &self,
        candidate: &OwnedType,
        context: Option<&str>,
        resolving: &mut HashSet<String>,
    ) -> Result<Option<Vec<StructShape>>, TypeEvaluationError> {
        let evaluated = self.evaluate_type_inner(candidate, context, resolving)?;
        let body = match evaluated {
            OwnedType::Struct(_) | OwnedType::Intersection(_) | OwnedType::Sum(_) => evaluated,
            dict if dict_arguments(&dict).is_some() => dict,
            other => match self.resolve_declaration_body(&other, context, resolving, Some)? {
                Some(body) => body,
                None => return Ok(None),
            },
        };
        match body {
            OwnedType::Struct(fields) => Ok(Some(vec![StructShape {
                fields,
                dicts: Vec::new(),
            }])),
            dict if dict_arguments(&dict).is_some() => Ok(Some(vec![StructShape {
                fields: Vec::new(),
                dicts: vec![dict],
            }])),
            OwnedType::Intersection(items) => {
                let mut merged = vec![StructShape::default()];
                for item in &items {
                    let Some(variants) = self.resolve_struct_variants(item, context, resolving)?
                    else {
                        return Ok(None);
                    };
                    merged = merged
                        .iter()
                        .flat_map(|left| {
                            variants.iter().map(move |right| {
                                let mut shape = left.clone();
                                shape.merge(right.clone());
                                shape
                            })
                        })
                        .collect();
                }
                Ok(Some(merged))
            }
            OwnedType::Sum(items) if !items.is_empty() => {
                let mut variants = Vec::new();
                for item in &items {
                    let Some(item) = self.resolve_struct_variants(item, context, resolving)? else {
                        return Ok(None);
                    };
                    variants.extend(item);
                }
                Ok(Some(variants))
            }
            _ => Ok(None),
        }
    }

    fn resolve_struct_fields(
        &self,
        candidate: &OwnedType,
        context: Option<&str>,
        resolving: &mut HashSet<String>,
    ) -> Result<Option<Vec<OwnedField>>, TypeEvaluationError> {
        Ok(self
            .resolve_struct_shape(candidate, context, resolving)?
            .filter(|shape| shape.dicts.is_empty())
            .map(|shape| shape.fields))
    }

    fn resolve_struct_shape(
        &self,
        candidate: &OwnedType,
        context: Option<&str>,
        resolving: &mut HashSet<String>,
    ) -> Result<Option<StructShape>, TypeEvaluationError> {
        Ok(self
            .resolve_struct_variants(candidate, context, resolving)?
            .and_then(|mut variants| match variants.len() {
                1 => variants.pop(),
                _ => None,
            }))
    }

    /// Resolves the fields of a struct-shaped type: a struct, a declaration or
    /// utility producing one, or an intersection whose members are all
    /// struct-shaped (fields are merged in member order). `None` when the type
    /// is not struct-shaped or allows extra `Dict` keys.
    pub fn struct_fields(
        &self,
        candidate: &OwnedType,
    ) -> Result<Option<Vec<OwnedField>>, TypeEvaluationError> {
        self.resolve_struct_fields(
            candidate,
            self.current_module.as_deref(),
            &mut HashSet::new(),
        )
    }

    /// Like [`Self::struct_fields`], but `Dict` members are kept as the
    /// shape's extra keys instead of making it non-struct-shaped.
    pub fn struct_shape(
        &self,
        candidate: &OwnedType,
    ) -> Result<Option<StructShape>, TypeEvaluationError> {
        self.resolve_struct_shape(
            candidate,
            self.current_module.as_deref(),
            &mut HashSet::new(),
        )
    }

    /// Resolves a model's shape without expanding non-struct field aliases.
    /// Target generators can then retain the aliases' validation and field
    /// metadata. Semantic evaluation continues to use transparent aliases.
    pub fn struct_shape_preserving_aliases(
        &self,
        candidate: &OwnedType,
    ) -> Result<Option<StructShape>, TypeEvaluationError> {
        let mut hierarchy = self.clone();
        for definition in self
            .types
            .values()
            .filter(|definition| definition.transparent_alias)
        {
            let ty = OwnedType::Qualified {
                module_path: definition.module_path.clone(),
                name: definition.name.clone(),
                arguments: vec![],
            };
            if matches!(self.struct_shape(&ty), Ok(None)) {
                let key = TypeKey {
                    module_path: definition.module_path.clone(),
                    name: definition.name.clone(),
                };
                if let Some(definition) = Arc::make_mut(&mut hierarchy.types).get_mut(&key) {
                    Arc::make_mut(definition).transparent_alias = false;
                }
            }
        }
        hierarchy.struct_shape(candidate)
    }

    /// The distinct literals of a (nested) literal sum in declaration order,
    /// or `None` when `candidate` is not made of literals only.
    pub fn literal_values(&self, candidate: &OwnedType) -> Option<Vec<OwnedLiteral>> {
        self.literal_values_in(candidate, self.current_module.as_deref())
            .ok()
            .flatten()
    }

    fn literal_values_in(
        &self,
        candidate: &OwnedType,
        context: Option<&str>,
    ) -> Result<Option<Vec<OwnedLiteral>>, TypeEvaluationError> {
        Ok(self
            .collect_literal_members(candidate, context, &mut HashSet::new())?
            .map(|members| {
                let mut values: Vec<OwnedLiteral> = Vec::new();
                for member in members {
                    if !values
                        .iter()
                        .any(|value| value.same_constant_value(&member.value))
                    {
                        values.push(member.value);
                    }
                }
                values
            }))
    }

    /// Every literal of a (nested) literal sum with the place it is spelled,
    /// duplicates included.
    pub fn literal_members(&self, candidate: &OwnedType) -> Option<Vec<LiteralMember>> {
        self.collect_literal_members(
            candidate,
            self.current_module.as_deref(),
            &mut HashSet::new(),
        )
        .ok()
        .flatten()
    }

    fn collect_literal_members(
        &self,
        candidate: &OwnedType,
        context: Option<&str>,
        visiting: &mut HashSet<TypeKey>,
    ) -> Result<Option<Vec<LiteralMember>>, TypeEvaluationError> {
        match candidate {
            OwnedType::Literal(value) => Ok(Some(vec![LiteralMember {
                value: value.clone(),
                declaration: None,
                index: 0,
            }])),
            OwnedType::Sum(items) => {
                let mut members = Vec::new();
                for (index, item) in items.iter().enumerate() {
                    let Some(item_members) =
                        self.collect_literal_members(item, context, visiting)?
                    else {
                        return Ok(None);
                    };
                    members.extend(item_members.into_iter().map(|member| {
                        if member.declaration.is_none() {
                            LiteralMember { index, ..member }
                        } else {
                            member
                        }
                    }));
                }
                Ok(Some(members))
            }
            OwnedType::Intersection(items) => {
                let mut literal_sums = Vec::new();
                let mut others = Vec::new();
                for item in items {
                    match self.collect_literal_members(item, context, visiting)? {
                        Some(members) => literal_sums.push(members),
                        None => others.push(item),
                    }
                }
                let mut literal_sums = literal_sums.into_iter();
                let Some(first) = literal_sums.next() else {
                    return Ok(None);
                };
                let rest = literal_sums.collect::<Vec<_>>();
                Ok(Some(
                    first
                        .into_iter()
                        .filter(|member| {
                            rest.iter().all(|members| {
                                members
                                    .iter()
                                    .any(|other| other.value.same_constant_value(&member.value))
                            }) && others.iter().all(|other| {
                                self.is_assignable_to(
                                    &OwnedType::Literal(member.value.clone()),
                                    &self.qualify_type(other, context),
                                )
                            })
                        })
                        .collect(),
                ))
            }
            OwnedType::Named { .. } | OwnedType::Qualified { .. } => {
                let (key, arguments) = match candidate {
                    OwnedType::Named { name, arguments } => {
                        let Some(key) = self.resolve_key(name, context) else {
                            return Ok(None);
                        };
                        (key, arguments)
                    }
                    OwnedType::Qualified {
                        module_path,
                        name,
                        arguments,
                    } => (
                        TypeKey {
                            module_path: module_path.clone(),
                            name: name.clone(),
                        },
                        arguments,
                    ),
                    _ => unreachable!(),
                };
                if key.module_path.is_none() && key.name == ty::NEVER {
                    return Ok(Some(vec![]));
                }
                let Some(definition) = self.types.get(&key) else {
                    return Ok(None);
                };
                let Some(body) = definition.body.as_ref() else {
                    return Ok(None);
                };
                if !visiting.insert(key.clone()) {
                    return Ok(None);
                }
                let qualified_arguments = arguments
                    .iter()
                    .map(|argument| self.qualify_type(argument, context))
                    .collect::<Vec<_>>();
                let substitutions = definition
                    .generic_params
                    .iter()
                    .zip(&qualified_arguments)
                    .map(|(parameter, argument)| (parameter.name.as_str(), argument))
                    .collect::<HashMap<_, _>>();
                let body = substitute_owned_type(body, &substitutions);
                let body = match &body {
                    OwnedType::Literal(_) | OwnedType::Sum(_) | OwnedType::Intersection(_) => body,
                    _ => self
                        .evaluate_type_inner(
                            &body,
                            definition.module_path.as_deref(),
                            &mut HashSet::new(),
                        )
                        .unwrap_or(body),
                };
                let members = self.collect_literal_members(
                    &body,
                    definition.module_path.as_deref(),
                    visiting,
                );
                visiting.remove(&key);
                Ok(members?.map(|members| {
                    members
                        .into_iter()
                        .map(|member| LiteralMember {
                            declaration: member
                                .declaration
                                .or_else(|| Some((key.module_path.clone(), key.name.clone()))),
                            ..member
                        })
                        .collect()
                }))
            }
            _ => Ok(None),
        }
    }

    fn resolve_literal_sum(
        &self,
        candidate: &OwnedType,
        context: Option<&str>,
        resolving: &mut HashSet<String>,
    ) -> Result<Option<Vec<OwnedType>>, TypeEvaluationError> {
        let evaluated = self.evaluate_type_inner(candidate, context, resolving)?;
        Ok(self
            .literal_values_in(&evaluated, context)?
            .map(|values| values.into_iter().map(OwnedType::Literal).collect()))
    }

    fn resolve_string_literal_sum(
        &self,
        candidate: &OwnedType,
        context: Option<&str>,
        resolving: &mut HashSet<String>,
    ) -> Result<Option<Vec<String>>, TypeEvaluationError> {
        Ok(self
            .resolve_literal_sum(candidate, context, resolving)?
            .and_then(|items| {
                items
                    .into_iter()
                    .map(|item| match item {
                        OwnedType::Literal(OwnedLiteral::String(value)) => Some(value),
                        _ => None,
                    })
                    .collect()
            }))
    }

    fn resolve_declaration_body<T>(
        &self,
        candidate: &OwnedType,
        context: Option<&str>,
        resolving: &mut HashSet<String>,
        extract: impl FnOnce(OwnedType) -> Option<T>,
    ) -> Result<Option<T>, TypeEvaluationError> {
        let (key, arguments) = match candidate {
            OwnedType::Named { name, arguments } => {
                let Some(key) = self.resolve_key(name, context) else {
                    return Ok(None);
                };
                (key, arguments)
            }
            OwnedType::Qualified {
                module_path,
                name,
                arguments,
            } => (
                TypeKey {
                    module_path: module_path.clone(),
                    name: name.clone(),
                },
                arguments,
            ),
            _ => return Ok(None),
        };
        let Some(definition) = self.types.get(&key) else {
            return Ok(None);
        };
        let Some(body) = definition.body.as_ref() else {
            return Ok(None);
        };
        let substitutions = definition
            .generic_params
            .iter()
            .zip(arguments)
            .map(|(parameter, argument)| (parameter.name.as_str(), argument))
            .collect::<HashMap<_, _>>();
        let body = substitute_owned_type(body, &substitutions);
        let body = self.evaluate_type_inner(&body, definition.module_path.as_deref(), resolving)?;
        Ok(extract(body))
    }

    /// Expands transparent aliases and evaluates type utilities so a target
    /// generator sees a concrete type. Falls back to the resolved form when a
    /// utility cannot be evaluated.
    pub fn resolve_for_target(&self, candidate: &OwnedType) -> OwnedType {
        let resolved = self.resolve_transparent_aliases(candidate);
        self.evaluate_type(&resolved).unwrap_or(resolved)
    }

    /// Expands source-level simple aliases and substitutes their generic
    /// parameters while retaining structs, enums, builtins, and plugin types
    /// as named target-language types.
    pub fn resolve_transparent_aliases(&self, candidate: &OwnedType) -> OwnedType {
        self.resolve_transparent_aliases_inner(
            candidate,
            self.current_module.as_deref(),
            &mut HashSet::new(),
        )
    }

    fn resolve_transparent_aliases_inner(
        &self,
        candidate: &OwnedType,
        context: Option<&str>,
        resolving: &mut HashSet<TypeKey>,
    ) -> OwnedType {
        match candidate {
            OwnedType::Array(inner) => OwnedType::Array(Box::new(
                self.resolve_transparent_aliases_inner(inner, context, resolving),
            )),
            OwnedType::Optional(inner) => OwnedType::Optional(Box::new(
                self.resolve_transparent_aliases_inner(inner, context, resolving),
            )),
            OwnedType::Tuple(items) => OwnedType::Tuple(
                items
                    .iter()
                    .map(|item| self.resolve_transparent_aliases_inner(item, context, resolving))
                    .collect(),
            ),
            OwnedType::Set(set) => OwnedType::Set(OwnedSet {
                element_type: Box::new(self.resolve_transparent_aliases_inner(
                    &set.element_type,
                    context,
                    resolving,
                )),
            }),
            OwnedType::Struct(fields) => OwnedType::Struct(
                fields
                    .iter()
                    .map(|field| OwnedField {
                        name: field.name.clone(),
                        ty: self.resolve_transparent_aliases_inner(&field.ty, context, resolving),
                        documentation: field.documentation.clone(),
                    })
                    .collect(),
            ),
            OwnedType::Enum(variants) => OwnedType::Enum(
                variants
                    .iter()
                    .map(|variant| OwnedField {
                        name: variant.name.clone(),
                        ty: self.resolve_transparent_aliases_inner(&variant.ty, context, resolving),
                        documentation: variant.documentation.clone(),
                    })
                    .collect(),
            ),
            OwnedType::Sum(items) => OwnedType::Sum(
                items
                    .iter()
                    .map(|item| self.resolve_transparent_aliases_inner(item, context, resolving))
                    .collect(),
            ),
            OwnedType::Intersection(items) => OwnedType::Intersection(
                items
                    .iter()
                    .map(|item| self.resolve_transparent_aliases_inner(item, context, resolving))
                    .collect(),
            ),
            OwnedType::Literal(_) => candidate.clone(),
            OwnedType::Generic { .. } => candidate.clone(),
            OwnedType::Named { name, arguments } => {
                let Some(key) = self.resolve_key(name, context) else {
                    return OwnedType::Named {
                        name: name.clone(),
                        arguments: arguments
                            .iter()
                            .map(|argument| {
                                self.resolve_transparent_aliases_inner(argument, context, resolving)
                            })
                            .collect(),
                    };
                };
                self.resolve_named_alias(key, arguments, context, resolving)
            }
            OwnedType::Qualified {
                module_path,
                name,
                arguments,
            } => self.resolve_named_alias(
                TypeKey {
                    module_path: module_path.clone(),
                    name: name.clone(),
                },
                arguments,
                context,
                resolving,
            ),
        }
    }

    fn resolve_named_alias(
        &self,
        key: TypeKey,
        arguments: &[OwnedType],
        argument_context: Option<&str>,
        resolving: &mut HashSet<TypeKey>,
    ) -> OwnedType {
        let qualified_arguments = arguments
            .iter()
            .map(|argument| self.qualify_type(argument, argument_context))
            .collect::<Vec<_>>();
        let Some(definition) = self.types.get(&key) else {
            return OwnedType::Qualified {
                module_path: key.module_path,
                name: key.name,
                arguments: qualified_arguments,
            };
        };

        if definition.transparent_alias && resolving.insert(key.clone()) {
            let substitutions = definition
                .generic_params
                .iter()
                .zip(&qualified_arguments)
                .map(|(parameter, argument)| (parameter.name.as_str(), argument))
                .collect::<HashMap<_, _>>();
            let expanded = definition
                .body
                .as_ref()
                .map(|body| substitute_owned_type(body, &substitutions))
                .map(|parent| {
                    self.resolve_transparent_aliases_inner(
                        &parent,
                        definition.module_path.as_deref(),
                        resolving,
                    )
                });
            resolving.remove(&key);
            if let Some(expanded) = expanded {
                return expanded;
            }
        }

        OwnedType::Qualified {
            module_path: key.module_path,
            name: key.name,
            arguments: qualified_arguments
                .iter()
                .map(|argument| {
                    self.resolve_transparent_aliases_inner(argument, argument_context, resolving)
                })
                .collect(),
        }
    }

    pub fn type_implements_trait(&self, candidate: &OwnedType, required: &XenoTrait) -> bool {
        if self.has_trait(required.name) {
            self.implements_trait(candidate, required.name)
        } else {
            let mut hierarchy = self.clone();
            hierarchy.insert_trait(required);
            hierarchy.implements_trait(candidate, required.name)
        }
    }

    pub fn implements_trait(&self, candidate: &OwnedType, required: &str) -> bool {
        let Some(required) = self.get_trait(required) else {
            return false;
        };
        if matches!(
            required.kind,
            OwnedTraitKind::Struct | OwnedTraitKind::Enum | OwnedTraitKind::Sum(_)
        ) {
            if let Ok(evaluated) = self.evaluate_type(candidate) {
                if evaluated != *candidate {
                    return self.type_implements_trait_inner(
                        &evaluated,
                        self.current_module.as_deref(),
                        required,
                        &mut HashSet::new(),
                    );
                }
            }
        }
        self.type_implements_trait_inner(
            candidate,
            self.current_module.as_deref(),
            required,
            &mut HashSet::new(),
        )
    }

    /// Returns the first pair of members whose intersection is provably empty.
    /// Unknown or structurally open domains are intentionally treated as
    /// potentially compatible to avoid rejecting valid source declarations.
    pub fn first_disjoint_intersection_pair(&self, items: &[OwnedType]) -> Option<(usize, usize)> {
        self.first_disjoint_intersection_pair_in(items, self.current_module.as_deref())
    }

    fn first_disjoint_intersection_pair_in(
        &self,
        items: &[OwnedType],
        context: Option<&str>,
    ) -> Option<(usize, usize)> {
        for left in 0..items.len() {
            for right in left + 1..items.len() {
                if self.types_are_disjoint_in(&items[left], &items[right], context) {
                    return Some((left, right));
                }
            }
        }
        None
    }

    pub fn intersection_is_never(&self, items: &[OwnedType]) -> bool {
        self.intersection_is_never_in(items, self.current_module.as_deref())
    }

    fn intersection_is_never_in(&self, items: &[OwnedType], context: Option<&str>) -> bool {
        if self
            .first_disjoint_intersection_pair_in(items, context)
            .is_some()
        {
            return true;
        }
        matches!(
            items.iter().fold(SemanticDomain::Unknown, |domain, item| {
                domain.intersection(self.semantic_domain(item, context, &mut HashSet::new()))
            }),
            SemanticDomain::Known(domains) if domains.is_empty()
        )
    }

    fn types_are_disjoint_in(
        &self,
        left: &OwnedType,
        right: &OwnedType,
        context: Option<&str>,
    ) -> bool {
        if let (OwnedType::Literal(left), OwnedType::Literal(right)) = (left, right) {
            return !left.same_constant_value(right);
        }

        let left = self.semantic_domain(left, context, &mut HashSet::new());
        let right = self.semantic_domain(right, context, &mut HashSet::new());
        left.is_disjoint_from(&right)
    }

    fn semantic_domain(
        &self,
        candidate: &OwnedType,
        context: Option<&str>,
        visiting: &mut HashSet<TypeKey>,
    ) -> SemanticDomain {
        match candidate {
            OwnedType::Optional(inner) => {
                let domain = self.semantic_domain(inner, context, visiting);
                domain.union(self.semantic_domain(&OwnedType::named(ty::NULL), context, visiting))
            }
            OwnedType::Literal(literal) => self.semantic_domain(
                &OwnedType::named(literal.semantic_type_name()),
                context,
                visiting,
            ),
            OwnedType::Tuple(_) | OwnedType::Set(_) | OwnedType::Array(_) => {
                self.semantic_domain(&OwnedType::named(ty::ARRAY), context, visiting)
            }
            OwnedType::Struct(_) => {
                self.semantic_domain(&OwnedType::named(ty::DICT), context, visiting)
            }
            OwnedType::Enum(_) => {
                self.semantic_domain(&OwnedType::named(ty::DICT), context, visiting)
            }
            OwnedType::Sum(items) => items
                .iter()
                .fold(SemanticDomain::Known(HashSet::new()), |domain, item| {
                    domain.union(self.semantic_domain(item, context, visiting))
                }),
            OwnedType::Intersection(items) => {
                items.iter().fold(SemanticDomain::Unknown, |domain, item| {
                    domain.intersection(self.semantic_domain(item, context, visiting))
                })
            }
            OwnedType::Generic {
                constraint,
                constraint_scope,
                ..
            } => constraint
                .as_deref()
                .map_or(SemanticDomain::Unknown, |constraint| {
                    if self.has_trait(constraint) {
                        SemanticDomain::Unknown
                    } else {
                        self.constraint_type(constraint, constraint_scope.as_deref())
                            .map_or(SemanticDomain::Unknown, |ty| {
                                self.semantic_domain(&ty, constraint_scope.as_deref(), visiting)
                            })
                    }
                }),
            OwnedType::Named { name, arguments } => {
                let Some(key) = self.resolve_key(name, context) else {
                    return SemanticDomain::Unknown;
                };
                self.named_semantic_domain(&key, arguments, context, visiting)
            }
            OwnedType::Qualified {
                module_path,
                name,
                arguments,
            } => self.named_semantic_domain(
                &TypeKey {
                    module_path: module_path.clone(),
                    name: name.clone(),
                },
                arguments,
                context,
                visiting,
            ),
        }
    }

    fn named_semantic_domain(
        &self,
        key: &TypeKey,
        arguments: &[OwnedType],
        argument_context: Option<&str>,
        visiting: &mut HashSet<TypeKey>,
    ) -> SemanticDomain {
        if key.module_path.is_none() && key.name == ty::NEVER {
            return SemanticDomain::Known(HashSet::new());
        }
        if key.module_path.is_none() && key.name == ty::ANY {
            return SemanticDomain::Unknown;
        }
        if key.module_path.is_none() && super::is_type_utility(&key.name) {
            return match self.evaluate_named_type(
                &key.name,
                arguments,
                argument_context,
                Some(None),
                &mut HashSet::new(),
            ) {
                Ok(OwnedType::Named { name, .. }) if name == key.name => SemanticDomain::Unknown,
                Ok(evaluated) => self.semantic_domain(&evaluated, argument_context, visiting),
                Err(_) => SemanticDomain::Unknown,
            };
        }
        let Some(definition) = self.types.get(key) else {
            return SemanticDomain::Unknown;
        };
        if !visiting.insert(key.clone()) {
            return SemanticDomain::Unknown;
        }

        let qualified_arguments = arguments
            .iter()
            .map(|argument| self.qualify_type(argument, argument_context))
            .collect::<Vec<_>>();
        let substitutions = definition
            .generic_params
            .iter()
            .zip(&qualified_arguments)
            .map(|(parameter, argument)| (parameter.name.as_str(), argument))
            .collect::<HashMap<_, _>>();

        let domain = if let Some(body) = &definition.body {
            let body = substitute_owned_type(body, &substitutions);
            self.semantic_domain(&body, definition.module_path.as_deref(), visiting)
        } else {
            let mut domain = SemanticDomain::Unknown;
            let mut has_specific_parent = false;
            for parent in &definition.parents {
                if matches!(parent, OwnedType::Named { name, .. } if name == ty::ANY) {
                    continue;
                }
                has_specific_parent = true;
                let parent = substitute_owned_type(parent, &substitutions);
                domain = domain.intersection(self.semantic_domain(
                    &parent,
                    definition.module_path.as_deref(),
                    visiting,
                ));
            }
            if has_specific_parent {
                domain
            } else {
                SemanticDomain::Known(HashSet::from([format!(
                    "{}:{}",
                    key.module_path.as_deref().unwrap_or("$builtin"),
                    key.name
                )]))
            }
        };

        visiting.remove(key);
        domain
    }

    fn tagged_base(ty: &OwnedType) -> Option<&OwnedType> {
        match ty {
            OwnedType::Named { name, arguments }
            | OwnedType::Qualified {
                module_path: None,
                name,
                arguments,
            } if name == ty::TAGGED && arguments.len() == 2 => arguments.first(),
            _ => None,
        }
    }

    fn type_implements_trait_inner(
        &self,
        candidate: &OwnedType,
        context: Option<&str>,
        required: &OwnedTrait,
        visited: &mut HashSet<String>,
    ) -> bool {
        if let Some(base) = Self::tagged_base(candidate) {
            return self.type_implements_trait_inner(base, context, required, visited);
        }
        if matches!(required.kind, OwnedTraitKind::Sum(_))
            && !visited.insert(format!(
                "trait:{}:{context:?}:{}",
                required.name,
                candidate.display_name()
            ))
        {
            return false;
        }
        match candidate {
            OwnedType::Optional(_) => return false,
            OwnedType::Literal(literal) => {
                return match &required.kind {
                    OwnedTraitKind::Literal => true,
                    OwnedTraitKind::LiteralType | OwnedTraitKind::Semantic => self
                        .type_implements_trait_inner(
                            &OwnedType::named(literal.semantic_type_name()),
                            context,
                            required,
                            visited,
                        ),
                    OwnedTraitKind::Sum(member) => self.get_trait(member).is_some_and(|member| {
                        self.type_implements_trait_inner(candidate, context, member, visited)
                    }),
                    _ => false,
                };
            }
            OwnedType::Tuple(_) | OwnedType::Set(_) => {
                return self.type_implements_trait_inner(
                    &OwnedType::named(ty::ARRAY),
                    context,
                    required,
                    visited,
                );
            }
            OwnedType::Struct(_) => {
                if matches!(required.kind, OwnedTraitKind::Struct) {
                    return true;
                }
                return self.type_implements_trait_inner(
                    &OwnedType::named(ty::DICT),
                    context,
                    required,
                    visited,
                );
            }
            OwnedType::Sum(items) => {
                return !items.is_empty()
                    && items.iter().all(|item| {
                        let Ok(item) = self.evaluate_type_inner(item, context, &mut HashSet::new())
                        else {
                            return false;
                        };
                        match &required.kind {
                            OwnedTraitKind::Sum(member)
                                if matches!(item, OwnedType::Literal(_)) =>
                            {
                                self.get_trait(member).is_some_and(|member| {
                                    self.type_implements_trait_inner(
                                        &item,
                                        context,
                                        member,
                                        &mut visited.clone(),
                                    )
                                })
                            }
                            _ => self.type_implements_trait_inner(
                                &item,
                                context,
                                required,
                                &mut visited.clone(),
                            ),
                        }
                    });
            }
            OwnedType::Intersection(items) => {
                if self.intersection_is_never_in(items, context) {
                    return true;
                }
                return items.iter().any(|item| {
                    self.type_implements_trait_inner(item, context, required, &mut visited.clone())
                });
            }
            OwnedType::Enum(_) => return matches!(required.kind, OwnedTraitKind::Enum),
            OwnedType::Named { .. }
            | OwnedType::Qualified { .. }
            | OwnedType::Array(_)
            | OwnedType::Generic { .. } => {}
        }

        let (key, arguments) = match candidate {
            OwnedType::Named { name, arguments } => {
                let Some(key) = self.resolve_key(name, context) else {
                    return false;
                };
                (key, arguments.as_slice())
            }
            OwnedType::Qualified {
                module_path,
                name,
                arguments,
            } => (
                TypeKey {
                    module_path: module_path.clone(),
                    name: name.clone(),
                },
                arguments.as_slice(),
            ),
            OwnedType::Array(_) => {
                let Some(key) = self.resolve_key(ty::ARRAY, None) else {
                    return false;
                };
                (key, &[][..])
            }
            OwnedType::Generic {
                constraint,
                constraint_scope,
                ..
            } => {
                return constraint.as_deref().is_some_and(|constraint| {
                    self.constraint_implies_trait(constraint, constraint_scope.as_deref(), required)
                });
            }
            _ => unreachable!("structural types are handled before named trait traversal"),
        };

        let visit_key = format!("{:?}:{}", key.module_path, candidate.display_name());
        if !visited.insert(visit_key) {
            return false;
        }
        let Some(definition) = self.types.get(&key) else {
            return false;
        };
        if key.module_path.is_none() && key.name == ty::NEVER {
            return true;
        }
        if definition
            .traits
            .iter()
            .any(|candidate_trait| self.trait_is_or_inherits(candidate_trait, &required.name))
        {
            return true;
        }

        let qualified_arguments = arguments
            .iter()
            .map(|argument| self.qualify_type(argument, context))
            .collect::<Vec<_>>();
        let substitutions = definition
            .generic_params
            .iter()
            .zip(&qualified_arguments)
            .map(|(parameter, argument)| (parameter.name.as_str(), argument))
            .collect::<HashMap<_, _>>();
        if definition.body.as_ref().is_some_and(|body| {
            let inspect_body = matches!(body, OwnedType::Sum(_) | OwnedType::Intersection(_))
                || matches!(
                    required.kind,
                    OwnedTraitKind::Struct | OwnedTraitKind::Enum | OwnedTraitKind::Sum(_)
                );
            inspect_body && {
                let body = substitute_owned_type(body, &substitutions);
                let body = self
                    .evaluate_type_inner(
                        &body,
                        definition.module_path.as_deref(),
                        &mut HashSet::new(),
                    )
                    .unwrap_or(body);
                self.type_implements_trait_inner(
                    &body,
                    definition.module_path.as_deref(),
                    required,
                    &mut visited.clone(),
                )
            }
        }) {
            return true;
        }
        definition
            .parents
            .iter()
            .map(|parent| substitute_owned_type(parent, &substitutions))
            .any(|parent| {
                self.type_implements_trait_inner(
                    &parent,
                    definition.module_path.as_deref(),
                    required,
                    visited,
                )
            })
    }

    pub fn is_type_compatible(&self, candidate: &OwnedType, target: &str) -> bool {
        self.is_type_compatible_in(
            candidate,
            self.current_module.as_deref(),
            target,
            self.current_module.as_deref(),
        )
    }

    /// Checks whether a concrete value/type can be assigned to an arbitrary
    /// target expression, including transparent aliases and constrained
    /// generic parameters.
    pub fn is_assignable_to(&self, candidate: &OwnedType, target: &OwnedType) -> bool {
        if self.is_never(candidate) {
            return true;
        }
        let candidate = self
            .evaluate_type(candidate)
            .unwrap_or_else(|_| candidate.clone());
        if let OwnedType::Generic {
            constraint: Some(constraint),
            constraint_scope,
            ..
        } = &candidate
        {
            if let Some(bound) = self.constraint_type(constraint, constraint_scope.as_deref()) {
                return self.is_assignable_to(&bound, target);
            }
        }
        match &candidate {
            OwnedType::Optional(inner) => {
                return self.is_assignable_to(inner, target)
                    && self.is_assignable_to(&OwnedType::named(ty::NULL), target);
            }
            OwnedType::Sum(items) => {
                return !items.is_empty()
                    && items.iter().all(|item| self.is_assignable_to(item, target));
            }
            _ => {}
        }
        let is_value = matches!(
            &candidate,
            OwnedType::Literal(_) | OwnedType::Tuple(_) | OwnedType::Struct(_)
        ) || is_null(&candidate);
        // A value is typed through its target's aliases, e.g. `8080` is a valid `Port`.
        let target = if is_value {
            self.resolve_for_target(target)
        } else {
            self.evaluate_type(target)
                .unwrap_or_else(|_| target.clone())
        };
        // The ordinary ancestry walk compares names only. A specialized form
        // or tag also requires the same arguments, including through aliases.
        if matches!(
            target,
            OwnedType::Named { .. } | OwnedType::Qualified { .. }
        ) {
            let resolved = self.resolve_transparent_aliases(&target);
            if let OwnedType::Qualified {
                module_path: None,
                name,
                arguments,
            } = &resolved
            {
                if matches!(name.as_str(), ty::FORM | ty::TAGGED) && !arguments.is_empty() {
                    let candidate = self.resolve_transparent_aliases(&candidate);
                    let mut current = &candidate;
                    while current != &resolved {
                        let Some(base) = Self::tagged_base(current) else {
                            return false;
                        };
                        current = base;
                    }
                    return true;
                }
            }
        }
        match &target {
            OwnedType::Optional(inner) => {
                self.is_assignable_to(&candidate, inner)
                    || self.is_assignable_to(&candidate, &OwnedType::named(ty::NULL))
            }
            OwnedType::Generic {
                constraint,
                constraint_scope,
                ..
            } => constraint.as_deref().is_some_and(|constraint| {
                self.satisfies_constraint(&candidate, constraint, constraint_scope.as_deref())
            }),
            OwnedType::Literal(target) => matches!(&candidate,
                OwnedType::Literal(value) if value.same_constant_value(target)),
            OwnedType::Sum(targets) => targets
                .iter()
                .any(|target| self.is_assignable_to(&candidate, target)),
            _ if matches!(candidate, OwnedType::Tuple(_) | OwnedType::Struct(_)) => {
                self.is_structure_assignable_to(&candidate, &target)
            }
            OwnedType::Intersection(targets) => targets
                .iter()
                .all(|target| self.is_assignable_to(&candidate, target)),
            OwnedType::Named { name, .. } => {
                self.integer_literal_fits_named_type(
                    &candidate,
                    name,
                    self.current_module.as_deref(),
                ) || self.is_type_compatible(&candidate, name)
                    || self.number_literal_fits_unbounded(&candidate, &target)
            }
            OwnedType::Qualified { .. } => {
                let OwnedType::Qualified {
                    module_path,
                    name,
                    arguments,
                } = target
                else {
                    unreachable!()
                };
                let key = TypeKey { module_path, name };
                if self.integer_literal_fits_type(&candidate, &key)
                    || self.is_type_compatible_inner(
                        &candidate,
                        self.current_module.as_deref(),
                        &key,
                        &mut HashSet::new(),
                    )
                {
                    return true;
                }
                let target = OwnedType::Qualified {
                    module_path: key.module_path,
                    name: key.name,
                    arguments,
                };
                self.number_literal_fits_unbounded(&candidate, &target)
            }
            target => &candidate == target,
        }
    }

    /// Uncast number literals are exact constants, so they also fit any
    /// unbounded integer, floating-point or decimal type, e.g. `f64 @min(0)`.
    fn number_literal_fits_unbounded(&self, candidate: &OwnedType, target: &OwnedType) -> bool {
        let wider: &[&str] = match candidate {
            OwnedType::Literal(OwnedLiteral::Integer { cast: None, .. }) => {
                &[ty::BIGINT, ty::F32, ty::DECIMAL]
            }
            OwnedType::Literal(OwnedLiteral::Float { cast: None, .. }) => &[ty::F32, ty::DECIMAL],
            _ => return false,
        };
        wider
            .iter()
            .any(|wider| self.is_assignable_to(&OwnedType::named(*wider), target))
    }

    /// List and struct values: `[]` fits any list, `{}` fits a `Dict` or a
    /// struct whose fields all accept `null`.
    fn is_structure_assignable_to(&self, candidate: &OwnedType, target: &OwnedType) -> bool {
        match (candidate, target) {
            (OwnedType::Tuple(items), OwnedType::Array(element)) => items
                .iter()
                .all(|item| self.is_assignable_to(item, element)),
            (OwnedType::Tuple(items), OwnedType::Tuple(targets)) => {
                items.len() == targets.len()
                    && items
                        .iter()
                        .zip(targets)
                        .all(|(item, target)| self.is_assignable_to(item, target))
            }
            (OwnedType::Tuple(items), OwnedType::Set(set)) => items
                .iter()
                .all(|item| self.is_assignable_to(item, &set.element_type)),
            (OwnedType::Tuple(_), OwnedType::Intersection(targets)) => targets
                .iter()
                .all(|target| self.is_assignable_to(candidate, target)),
            (OwnedType::Struct(fields), target) => {
                let Ok(Some(shape)) = self.struct_shape(target) else {
                    return false;
                };
                let null = OwnedType::named(ty::NULL);
                fields.iter().all(|field| {
                    match shape.fields.iter().find(|known| known.name == field.name) {
                        Some(known) => self.is_assignable_to(&field.ty, &known.ty),
                        None => {
                            !shape.dicts.is_empty() && {
                                let key =
                                    OwnedType::Literal(OwnedLiteral::String(field.name.clone()));
                                shape.dicts.iter().all(|dict| {
                                    dict_arguments(dict).is_some_and(|(key_type, value)| {
                                        self.is_assignable_to(&key, key_type)
                                            && self.is_assignable_to(&field.ty, value)
                                    })
                                })
                            }
                        }
                    }
                }) && shape.fields.iter().all(|known| {
                    fields.iter().any(|field| field.name == known.name)
                        || self.is_assignable_to(&null, &known.ty)
                })
            }
            _ => false,
        }
    }

    fn integer_literal_fits_named_type(
        &self,
        candidate: &OwnedType,
        target: &str,
        context: Option<&str>,
    ) -> bool {
        self.resolve_key(target, context)
            .is_some_and(|target| self.integer_literal_fits_type(candidate, &target))
    }

    fn is_never(&self, candidate: &OwnedType) -> bool {
        self.evaluate_type(candidate).is_ok_and(
            |candidate| matches!(candidate, OwnedType::Named { name, .. } if name == ty::NEVER),
        )
    }

    fn integer_literal_fits_type(&self, candidate: &OwnedType, target: &TypeKey) -> bool {
        if target.module_path.is_some() || !self.types.contains_key(target) {
            return false;
        }
        let OwnedType::Literal(OwnedLiteral::Integer { value, .. }) = candidate else {
            return false;
        };
        parse_fixed_integer_representation(&target.name)
            .is_some_and(|representation| integer_fits(value, representation))
    }

    pub fn descends_from_static_type(&self, candidate: &OwnedType, target: &XenoType) -> bool {
        self.descends_from_semantic_type(candidate, target.name)
    }

    pub fn descends_from_semantic_type(&self, candidate: &OwnedType, target: &str) -> bool {
        let target_key = TypeKey {
            module_path: None,
            name: target.to_string(),
        };
        self.types.contains_key(&target_key)
            && self.is_type_compatible_inner(
                candidate,
                self.current_module.as_deref(),
                &target_key,
                &mut HashSet::new(),
            )
    }

    fn is_type_compatible_in(
        &self,
        candidate: &OwnedType,
        candidate_context: Option<&str>,
        target: &str,
        target_context: Option<&str>,
    ) -> bool {
        if target == ty::ANY && self.resolve_key(target, target_context).is_some() {
            return true;
        }
        let Some(target_key) = self.resolve_key(target, target_context) else {
            return false;
        };
        self.is_type_compatible_inner(
            candidate,
            candidate_context,
            &target_key,
            &mut HashSet::new(),
        )
    }

    fn is_type_compatible_inner(
        &self,
        candidate: &OwnedType,
        context: Option<&str>,
        target: &TypeKey,
        visited: &mut HashSet<String>,
    ) -> bool {
        if target.module_path.is_none() && target.name == ty::ANY {
            return true;
        }

        match candidate {
            OwnedType::Optional(inner) => {
                return self.is_type_compatible_inner(inner, context, target, &mut visited.clone())
                    && self.is_type_compatible_inner(
                        &OwnedType::named(ty::NULL),
                        context,
                        target,
                        &mut visited.clone(),
                    );
            }
            OwnedType::Literal(literal) => {
                return self.is_type_compatible_inner(
                    &OwnedType::named(literal.semantic_type_name()),
                    context,
                    target,
                    visited,
                );
            }
            OwnedType::Tuple(_) | OwnedType::Set(_) => {
                return self.is_type_compatible_inner(
                    &OwnedType::named(ty::ARRAY),
                    context,
                    target,
                    visited,
                );
            }
            OwnedType::Struct(_) => {
                return self.is_type_compatible_inner(
                    &OwnedType::named(ty::DICT),
                    context,
                    target,
                    visited,
                );
            }
            OwnedType::Sum(items) => {
                return !items.is_empty()
                    && items.iter().all(|item| {
                        self.is_type_compatible_inner(item, context, target, &mut visited.clone())
                    });
            }
            OwnedType::Intersection(items) => {
                if self.intersection_is_never_in(items, context) {
                    return true;
                }
                return items.iter().any(|item| {
                    self.is_type_compatible_inner(item, context, target, &mut visited.clone())
                });
            }
            OwnedType::Enum(_) => return false,
            OwnedType::Named { .. }
            | OwnedType::Qualified { .. }
            | OwnedType::Array(_)
            | OwnedType::Generic { .. } => {}
        }

        let (key, arguments) = match candidate {
            OwnedType::Named { name, arguments } => {
                let Some(key) = self.resolve_key(name, context) else {
                    return false;
                };
                (key, arguments.as_slice())
            }
            OwnedType::Qualified {
                module_path,
                name,
                arguments,
            } => (
                TypeKey {
                    module_path: module_path.clone(),
                    name: name.clone(),
                },
                arguments.as_slice(),
            ),
            OwnedType::Array(_) => {
                let Some(key) = self.resolve_key(ty::ARRAY, None) else {
                    return false;
                };
                (key, &[][..])
            }
            OwnedType::Generic {
                constraint,
                constraint_scope,
                ..
            } => {
                return constraint.as_deref().is_some_and(|constraint| {
                    self.constraint_implies(constraint, constraint_scope.as_deref(), target)
                });
            }
            _ => unreachable!("structural types are handled before named compatibility traversal"),
        };

        if key == *target {
            return true;
        }
        if let Some(base) = Self::tagged_base(candidate) {
            return self.is_type_compatible_inner(base, context, target, visited);
        }
        if key.module_path.is_none() && key.name == ty::NEVER {
            return true;
        }
        let visit_key = format!("{:?}:{}", key.module_path, candidate.display_name());
        if key.module_path.is_none() && key.name == ty::ANY || !visited.insert(visit_key) {
            return false;
        }
        let Some(definition) = self.types.get(&key) else {
            return false;
        };
        let qualified_arguments = arguments
            .iter()
            .map(|argument| self.qualify_type(argument, context))
            .collect::<Vec<_>>();
        let substitutions = definition
            .generic_params
            .iter()
            .zip(&qualified_arguments)
            .map(|(parameter, argument)| (parameter.name.as_str(), argument))
            .collect::<HashMap<_, _>>();
        if definition.body.as_ref().is_some_and(|body| {
            if !matches!(body, OwnedType::Sum(_) | OwnedType::Intersection(_)) {
                return false;
            }
            let body = substitute_owned_type(body, &substitutions);
            let body = self
                .evaluate_type_inner(
                    &body,
                    definition.module_path.as_deref(),
                    &mut HashSet::new(),
                )
                .unwrap_or(body);
            self.is_type_compatible_inner(
                &body,
                definition.module_path.as_deref(),
                target,
                &mut visited.clone(),
            )
        }) {
            return true;
        }
        definition
            .parents
            .iter()
            .map(|parent| substitute_owned_type(parent, &substitutions))
            .any(|parent| {
                self.is_type_compatible_inner(
                    &parent,
                    definition.module_path.as_deref(),
                    target,
                    visited,
                )
            })
    }

    /// Resolves a type bound in its declaring module, including inline `?T`.
    fn constraint_type(&self, constraint: &str, context: Option<&str>) -> Option<OwnedType> {
        let optional = constraint.strip_prefix('?');
        let key = self.resolve_key(optional.unwrap_or(constraint).trim(), context)?;
        let ty = OwnedType::Qualified {
            module_path: key.module_path,
            name: key.name,
            arguments: Vec::new(),
        };
        Some(if optional.is_some() {
            optional_type(ty)
        } else {
            ty
        })
    }

    /// Checks a concrete or generic candidate against a type/trait constraint.
    pub fn satisfies_constraint(
        &self,
        candidate: &OwnedType,
        constraint: &str,
        constraint_scope: Option<&str>,
    ) -> bool {
        if let Some(required_trait) = self.get_trait(constraint) {
            self.implements_trait(candidate, &required_trait.name)
        } else {
            self.constraint_type(constraint, constraint_scope)
                .is_some_and(|target| self.is_assignable_to(candidate, &target))
        }
    }

    fn constraint_implies(
        &self,
        candidate_constraint: &str,
        candidate_scope: Option<&str>,
        required: &TypeKey,
    ) -> bool {
        if self.get_trait(candidate_constraint).is_some() {
            return false;
        }
        let Some(candidate) = self.constraint_type(candidate_constraint, candidate_scope) else {
            return false;
        };
        self.is_type_compatible_inner(&candidate, candidate_scope, required, &mut HashSet::new())
    }

    fn constraint_implies_trait(
        &self,
        candidate_constraint: &str,
        candidate_scope: Option<&str>,
        required: &OwnedTrait,
    ) -> bool {
        if let Some(candidate_trait) = self.get_trait(candidate_constraint) {
            self.trait_is_or_inherits(&candidate_trait.name, &required.name)
        } else {
            self.constraint_type(candidate_constraint, candidate_scope)
                .is_some_and(|candidate| {
                    self.type_implements_trait_inner(
                        &candidate,
                        candidate_scope,
                        required,
                        &mut HashSet::new(),
                    )
                })
        }
    }

    fn resolve_type(&self, name: &str, context: Option<&str>) -> Option<&TypeDefinition> {
        let key = self.resolve_key(name, context)?;
        self.types.get(&key).map(Arc::as_ref)
    }

    fn resolve_key(&self, name: &str, context: Option<&str>) -> Option<TypeKey> {
        if let Some(module_path) = context {
            let local = TypeKey {
                module_path: Some(module_path.to_string()),
                name: name.to_string(),
            };
            if self.types.contains_key(&local) {
                return Some(local);
            }
            for import in self
                .module_imports
                .get(module_path)
                .map(Vec::as_slice)
                .unwrap_or(&[])
            {
                if self
                    .module_bindings
                    .get(module_path)
                    .is_some_and(|bindings| {
                        !bindings
                            .get(import)
                            .is_some_and(|names| names.iter().any(|n| n == name))
                    })
                {
                    continue;
                }
                let imported = TypeKey {
                    module_path: Some(import.clone()),
                    name: name.to_string(),
                };
                if self.types.contains_key(&imported) {
                    return Some(imported);
                }
            }
        }

        let semantic = TypeKey {
            module_path: None,
            name: name.to_string(),
        };
        self.types.contains_key(&semantic).then_some(semantic)
    }

    fn qualify_type(&self, ty: &OwnedType, context: Option<&str>) -> OwnedType {
        match ty {
            OwnedType::Named { name, arguments } => {
                let arguments = arguments
                    .iter()
                    .map(|argument| self.qualify_type(argument, context))
                    .collect();
                match self.resolve_key(name, context) {
                    Some(key) => OwnedType::Qualified {
                        module_path: key.module_path,
                        name: key.name,
                        arguments,
                    },
                    None => OwnedType::Named {
                        name: name.clone(),
                        arguments,
                    },
                }
            }
            OwnedType::Qualified { .. } | OwnedType::Generic { .. } | OwnedType::Literal(_) => {
                ty.clone()
            }
            OwnedType::Array(inner) => {
                OwnedType::Array(Box::new(self.qualify_type(inner, context)))
            }
            OwnedType::Optional(inner) => {
                OwnedType::Optional(Box::new(self.qualify_type(inner, context)))
            }
            OwnedType::Tuple(items) => OwnedType::Tuple(
                items
                    .iter()
                    .map(|item| self.qualify_type(item, context))
                    .collect(),
            ),
            OwnedType::Set(set) => OwnedType::Set(OwnedSet {
                element_type: Box::new(self.qualify_type(&set.element_type, context)),
            }),
            OwnedType::Struct(fields) => OwnedType::Struct(
                fields
                    .iter()
                    .map(|field| OwnedField {
                        name: field.name.clone(),
                        ty: self.qualify_type(&field.ty, context),
                        documentation: field.documentation.clone(),
                    })
                    .collect(),
            ),
            OwnedType::Enum(variants) => OwnedType::Enum(
                variants
                    .iter()
                    .map(|variant| OwnedField {
                        name: variant.name.clone(),
                        ty: self.qualify_type(&variant.ty, context),
                        documentation: variant.documentation.clone(),
                    })
                    .collect(),
            ),
            OwnedType::Sum(items) => OwnedType::Sum(
                items
                    .iter()
                    .map(|item| self.qualify_type(item, context))
                    .collect(),
            ),
            OwnedType::Intersection(items) => OwnedType::Intersection(
                items
                    .iter()
                    .map(|item| self.qualify_type(item, context))
                    .collect(),
            ),
        }
    }
}

fn is_null(candidate: &OwnedType) -> bool {
    matches!(candidate, OwnedType::Named { name, arguments } if name == ty::NULL && arguments.is_empty())
}

pub fn type_parents(ty: &Type, source: &str) -> Vec<OwnedType> {
    match ty {
        Type::Simple(simple) => vec![simple_to_owned_type(simple, source)],
        Type::Intersection(types) => types
            .iter()
            .map(|item| simple_to_owned_type(item, source))
            .collect(),
        Type::Sum(_) => vec![OwnedType::named(ty::ANY)],
        Type::Tuple(_) | Type::Set(_) => vec![OwnedType::named(ty::ARRAY)],
        Type::Struct(_) => vec![OwnedType::named(ty::DICT)],
        Type::Enum(_) => vec![OwnedType::named(ty::ANY)],
    }
}

pub fn type_to_owned_type(ty: &Type, source: &str) -> OwnedType {
    match ty {
        Type::Simple(simple) => simple_to_owned_type(simple, source),
        Type::Tuple(items) => OwnedType::Tuple(
            items
                .iter()
                .map(|item| simple_to_owned_type(item, source))
                .collect(),
        ),
        Type::Set(set) => OwnedType::Set(OwnedSet {
            element_type: Box::new(simple_to_owned_type(&set.element_type, source)),
        }),
        Type::Struct(fields) => OwnedType::Struct(fields_to_owned(fields, source)),
        Type::Enum(variants) => OwnedType::Enum(fields_to_owned(variants, source)),
        Type::Sum(items) => OwnedType::Sum(
            items
                .iter()
                .map(|item| simple_to_owned_type(item, source))
                .collect(),
        ),
        Type::Intersection(items) => OwnedType::Intersection(
            items
                .iter()
                .map(|item| simple_to_owned_type(item, source))
                .collect(),
        ),
    }
}

fn fields_to_owned(fields: &[crate::parser::KeyValExpr], source: &str) -> Vec<OwnedField> {
    fields
        .iter()
        .map(|(name, ty, documentation)| OwnedField {
            name: name.text(source).to_string(),
            ty: simple_to_owned_type(ty, source),
            documentation: documentation
                .map(|documentation| extract_documentation(&documentation, source).to_string()),
        })
        .collect()
}

pub fn simple_to_owned_type(simple: &SimpleType, source: &str) -> OwnedType {
    match simple {
        SimpleType::Optional(inner) => optional_type(simple_to_owned_type(inner, source)),
        SimpleType::Identifier(identifier, arguments) => OwnedType::Named {
            name: identifier.text(source).to_string(),
            arguments: arguments
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .map(|item| simple_to_owned_type(item, source))
                .collect(),
        },
        SimpleType::Array(identifier, arguments) => OwnedType::Array(Box::new(OwnedType::Named {
            name: identifier.text(source).to_string(),
            arguments: arguments
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .map(|item| simple_to_owned_type(item, source))
                .collect(),
        })),
        SimpleType::Literal(literal) => OwnedType::Literal(literal_to_owned(literal, source)),
    }
}

pub fn literal_to_owned(literal: &Literal, source: &str) -> OwnedLiteral {
    match literal {
        Literal::Int(literal) => OwnedLiteral::Integer {
            value: literal.value.clone(),
            representation: literal.representation,
            cast: literal.cast.map(|cast| cast.text(source).to_string()),
        },
        Literal::Float(literal) => OwnedLiteral::Float {
            value: literal.value.clone(),
            representation: literal.representation,
            cast: literal.cast.map(|cast| cast.text(source).to_string()),
        },
        Literal::String(value, _) => OwnedLiteral::String(value.clone()),
        Literal::Boolean(value, _) => OwnedLiteral::Boolean(*value),
    }
}

/// Adds `fields` to an intersection's merged field list. A key present in
/// both members must satisfy both: equal types collapse, a required member
/// wins over the same optional type, other types become an intersection.
fn merge_struct_fields(merged: &mut Vec<OwnedField>, fields: Vec<OwnedField>) {
    for field in fields {
        let Some(existing) = merged
            .iter_mut()
            .find(|existing| existing.name == field.name)
        else {
            merged.push(field);
            continue;
        };
        if existing.documentation.is_none() {
            existing.documentation = field.documentation;
        }
        if existing.ty == field.ty {
            continue;
        }
        let both_optional = matches!(existing.ty, OwnedType::Optional(_))
            && matches!(field.ty, OwnedType::Optional(_));
        let left = required_type(existing.ty.clone());
        let right = required_type(field.ty.clone());
        let combined = if left == right {
            left
        } else {
            OwnedType::Intersection(vec![left, right])
        };
        existing.ty = if both_optional {
            optional_type(combined)
        } else {
            combined
        };
    }
}

/// TypeScript `keyof` semantics for a union: only keys of every variant, with
/// the union of their types. A key missing from a variant is still common
/// when that variant's `Dict` allows it.
fn common_struct_shape(mut variants: Vec<StructShape>) -> StructShape {
    if variants.len() <= 1 {
        return variants.pop().unwrap_or_default();
    }
    let mut names = Vec::new();
    for variant in &variants {
        for field in &variant.fields {
            if !names.contains(&field.name) {
                names.push(field.name.clone());
            }
        }
    }
    let fields = names
        .into_iter()
        .filter_map(|name| {
            let mut documentation = None;
            let mut types = Vec::new();
            for variant in &variants {
                let ty = match variant.fields.iter().find(|field| field.name == name) {
                    Some(field) => {
                        documentation = documentation.or_else(|| field.documentation.clone());
                        field.ty.clone()
                    }
                    None => variant.extra_value_type()?,
                };
                if !types.contains(&ty) {
                    types.push(ty);
                }
            }
            Some(OwnedField {
                name,
                ty: match types.len() {
                    1 => types.pop()?,
                    _ => OwnedType::Sum(types),
                },
                documentation,
            })
        })
        .collect();
    let dicts = variants[0]
        .dicts
        .iter()
        .filter(|dict| {
            variants[1..]
                .iter()
                .all(|variant| variant.dicts.contains(dict))
        })
        .cloned()
        .collect();
    StructShape { fields, dicts }
}

/// Homomorphic utilities distribute over a union of structs.
fn map_struct_variants(
    variants: Vec<StructShape>,
    map: impl Fn(OwnedType) -> OwnedType,
) -> OwnedType {
    let mut structs = variants
        .into_iter()
        .map(|mut shape| {
            for field in &mut shape.fields {
                field.ty = map(field.ty.clone());
            }
            shape.into_type()
        })
        .collect::<Vec<_>>();
    match structs.len() {
        1 => structs.pop().expect("one variant"),
        _ => OwnedType::Sum(structs),
    }
}

fn narrowest_integer_type(representation: IntegerRepresentation) -> &'static str {
    let IntegerSize::Bits(bits) = representation.size else {
        return ty::BIGINT;
    };
    match (representation.signed, bits) {
        (false, 0..=4) => ty::U4,
        (false, 5..=8) => ty::U8,
        (false, 9..=16) => ty::U16,
        (false, 17..=32) => ty::U32,
        (false, 33..=64) => ty::U64,
        (false, 65..=128) => ty::U128,
        (true, 0..=4) => ty::I4,
        (true, 5..=8) => ty::I8,
        (true, 9..=16) => ty::I16,
        (true, 17..=32) => ty::I32,
        (true, 33..=64) => ty::I64,
        (true, 65..=128) => ty::I128,
        _ => ty::BIGINT,
    }
}

fn optional_type(ty: OwnedType) -> OwnedType {
    match ty {
        OwnedType::Optional(_) => ty,
        _ => OwnedType::Optional(Box::new(ty)),
    }
}

fn required_type(ty: OwnedType) -> OwnedType {
    match ty {
        OwnedType::Optional(inner) => *inner,
        _ => ty,
    }
}

fn validate_struct_keys(
    utility: &'static str,
    target: &OwnedType,
    fields: &[OwnedField],
    keys: &[String],
) -> Result<(), TypeEvaluationError> {
    for key in keys {
        if !fields.iter().any(|field| field.name == *key) {
            return Err(TypeEvaluationError::UnknownStructKey {
                utility,
                key: key.clone(),
                target: target.display_name(),
            });
        }
    }
    Ok(())
}

fn substitute_owned_type(ty: &OwnedType, substitutions: &HashMap<&str, &OwnedType>) -> OwnedType {
    match ty {
        OwnedType::Named { name, arguments } if arguments.is_empty() => substitutions
            .get(name.as_str())
            .map(|replacement| (*replacement).clone())
            .unwrap_or_else(|| ty.clone()),
        OwnedType::Named { name, arguments } => OwnedType::Named {
            name: name.clone(),
            arguments: arguments
                .iter()
                .map(|argument| substitute_owned_type(argument, substitutions))
                .collect(),
        },
        OwnedType::Qualified {
            module_path,
            name,
            arguments,
        } => OwnedType::Qualified {
            module_path: module_path.clone(),
            name: name.clone(),
            arguments: arguments
                .iter()
                .map(|argument| substitute_owned_type(argument, substitutions))
                .collect(),
        },
        OwnedType::Array(inner) => {
            OwnedType::Array(Box::new(substitute_owned_type(inner, substitutions)))
        }
        OwnedType::Optional(inner) => optional_type(substitute_owned_type(inner, substitutions)),
        OwnedType::Tuple(items) => OwnedType::Tuple(
            items
                .iter()
                .map(|item| substitute_owned_type(item, substitutions))
                .collect(),
        ),
        OwnedType::Set(set) => OwnedType::Set(OwnedSet {
            element_type: Box::new(substitute_owned_type(&set.element_type, substitutions)),
        }),
        OwnedType::Struct(fields) => OwnedType::Struct(
            fields
                .iter()
                .map(|field| OwnedField {
                    name: field.name.clone(),
                    ty: substitute_owned_type(&field.ty, substitutions),
                    documentation: field.documentation.clone(),
                })
                .collect(),
        ),
        OwnedType::Enum(variants) => OwnedType::Enum(
            variants
                .iter()
                .map(|variant| OwnedField {
                    name: variant.name.clone(),
                    ty: substitute_owned_type(&variant.ty, substitutions),
                    documentation: variant.documentation.clone(),
                })
                .collect(),
        ),
        OwnedType::Sum(items) => OwnedType::Sum(
            items
                .iter()
                .map(|item| substitute_owned_type(item, substitutions))
                .collect(),
        ),
        OwnedType::Intersection(items) => OwnedType::Intersection(
            items
                .iter()
                .map(|item| substitute_owned_type(item, substitutions))
                .collect(),
        ),
        OwnedType::Literal(_) => ty.clone(),
        OwnedType::Generic { .. } => ty.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::semantic::{
        ANY,
        BUILTIN_TRAITS,
        BUILTIN_TYPES,
        ENUM,
        INTEGER_LITERAL,
        KEY_TRAIT,
        LITERAL_SUM,
        NUMERIC,
        STRING_LITERAL_SUM,
        STRUCT,
    };

    #[test]
    fn declaration_annotations_keep_every_argument_in_order() {
        let source = "type A = string @outer(1, /^a$/, @inner(/b/, \"c\"));";
        let tokens = crate::lexer::Lexer::tokenize(source).expect("source must lex");
        let (ast, diagnostics) = crate::parser::Parser::parse(&tokens, source);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let crate::parser::Declaration::Type { ty, .. } = &ast[0] else {
            panic!("expected a type declaration");
        };

        let annotations = declaration_annotations(&ty.1, source);
        let integer = |value: &OwnedType| matches!(value, OwnedType::Literal(OwnedLiteral::Integer { value, .. }) if *value == 1.into());
        assert_eq!(annotations[0].name, "outer");
        assert!(annotations[0].type_argument(0).is_some_and(integer));
        assert_eq!(annotations[0].type_argument(1), None);
        assert_eq!(
            annotations[0].arguments[1..],
            [
                AnnotationArgument::Regex("/^a$/".to_string()),
                AnnotationArgument::Annotation(DeclarationAnnotation {
                    name: "inner".to_string(),
                    arguments: vec![
                        AnnotationArgument::Regex("/b/".to_string()),
                        AnnotationArgument::Type(OwnedType::Literal(OwnedLiteral::String(
                            "c".to_string()
                        ))),
                    ],
                }),
            ]
        );
    }

    #[test]
    fn tags_refine_the_base_and_forms_keep_their_payload() {
        let hierarchy = utility_hierarchy();
        let tagged = |tag| OwnedType::Named {
            name: "tagged".into(),
            arguments: vec![OwnedType::named("string"), OwnedType::named(tag)],
        };
        let form = |payload| OwnedType::Named {
            name: "form".into(),
            arguments: vec![payload],
        };
        let user = tagged("User");
        assert!(hierarchy.is_assignable_to(&user, &OwnedType::named("string")));
        assert!(hierarchy.implements_trait(&user, "KeyTrait"));
        assert!(!hierarchy.is_assignable_to(&OwnedType::named("string"), &user));
        assert!(!hierarchy.is_assignable_to(&user, &tagged("bool")));
        assert!(hierarchy.is_assignable_to(&form(user.clone()), &form(user.clone())));
        assert!(!hierarchy.is_assignable_to(&form(user), &form(tagged("bool"))));
    }

    #[test]
    fn integer_literals_are_assignable_when_their_values_fit_the_target() {
        let hierarchy = utility_hierarchy();
        let literal = |value: i64, signed: bool, bits: u64| {
            OwnedType::Literal(OwnedLiteral::Integer {
                value: value.into(),
                representation: IntegerRepresentation {
                    signed,
                    size: IntegerSize::Bits(bits),
                },
                cast: None,
            })
        };

        assert!(hierarchy.is_assignable_to(&literal(7, false, 3), &OwnedType::named("i4")));
        assert!(hierarchy.is_assignable_to(&literal(-8, true, 4), &OwnedType::named("i4")));
        assert!(!hierarchy.is_assignable_to(&literal(8, false, 4), &OwnedType::named("i4")));
        assert!(!hierarchy.is_assignable_to(&literal(-9, true, 5), &OwnedType::named("i4")));
        assert!(!hierarchy.is_assignable_to(&literal(-1, true, 1), &OwnedType::named("u4")));
        assert!(hierarchy.is_assignable_to(&literal(15, false, 4), &OwnedType::named("u4")));
        assert!(!hierarchy.is_assignable_to(&literal(16, false, 5), &OwnedType::named("u4")));

        let explicitly_u4 = OwnedType::Literal(OwnedLiteral::Integer {
            value: 7.into(),
            representation: IntegerRepresentation {
                signed: false,
                size: IntegerSize::Bits(4),
            },
            cast: Some("u4".to_string()),
        });
        assert!(hierarchy.is_assignable_to(&explicitly_u4, &OwnedType::named("i4")));

        assert!(
            !hierarchy.is_assignable_to(&OwnedType::named("u4"), &OwnedType::named("i4")),
            "range-aware coercion must apply only to constants, not the entire u4 type"
        );
    }

    #[test]
    fn unconstrained_generics_are_compatible_with_any() {
        let mut hierarchy = TypeHierarchy::default();
        hierarchy.insert_semantic_type(&ANY);

        let candidate = OwnedType::Generic {
            name: "T".to_string(),
            constraint: None,
            constraint_scope: Some("test".to_string()),
        };

        assert!(hierarchy.descends_from_static_type(&candidate, &ANY));
    }

    #[test]
    fn transparent_generic_aliases_expand_recursively() {
        let mut hierarchy = TypeHierarchy::default();
        hierarchy.set_current_module("test");
        hierarchy.register_module("test", Vec::new());
        hierarchy.insert_declaration(
            "test",
            "Identity",
            TypeDeclarationInfo {
                generic_params: vec![generic("T")],
                parents: vec![OwnedType::named("T")],
                body: OwnedType::named("T"),
                transparent_alias: true,
            },
        );
        let items_body = OwnedType::Array(Box::new(OwnedType::Named {
            name: "Identity".to_string(),
            arguments: vec![OwnedType::named("T")],
        }));
        hierarchy.insert_declaration(
            "test",
            "Items",
            TypeDeclarationInfo {
                generic_params: vec![generic("T")],
                parents: vec![items_body.clone()],
                body: items_body,
                transparent_alias: true,
            },
        );

        let resolved = hierarchy.resolve_transparent_aliases(&OwnedType::Named {
            name: "Items".to_string(),
            arguments: vec![OwnedType::named("u8")],
        });

        assert_eq!(
            resolved,
            OwnedType::Array(Box::new(OwnedType::Named {
                name: "u8".to_string(),
                arguments: Vec::new(),
            }))
        );
    }

    #[test]
    fn concrete_generic_declarations_are_not_expanded() {
        let mut hierarchy = TypeHierarchy::default();
        hierarchy.set_current_module("test");
        hierarchy.register_module("test", Vec::new());
        hierarchy.insert_declaration(
            "test",
            "Box",
            TypeDeclarationInfo {
                generic_params: vec![generic("T")],
                parents: vec![OwnedType::named("Dict")],
                body: OwnedType::Struct(Vec::new()),
                transparent_alias: false,
            },
        );

        let resolved = hierarchy.resolve_transparent_aliases(&OwnedType::Named {
            name: "Box".to_string(),
            arguments: vec![OwnedType::named("string")],
        });

        assert_eq!(
            resolved,
            OwnedType::Qualified {
                module_path: Some("test".to_string()),
                name: "Box".to_string(),
                arguments: vec![OwnedType::Named {
                    name: "string".to_string(),
                    arguments: Vec::new(),
                }],
            }
        );
    }

    #[test]
    fn structural_constraints_support_singleton_and_multi_member_sums() {
        let mut hierarchy = utility_hierarchy();
        hierarchy.insert_declaration(
            "test",
            "TextKeys",
            declaration(OwnedType::Sum(vec![
                string_literal("id"),
                string_literal("name"),
            ])),
        );
        hierarchy.insert_declaration(
            "test",
            "MixedLiterals",
            declaration(OwnedType::Sum(vec![
                string_literal("id"),
                OwnedType::Literal(OwnedLiteral::Boolean(true)),
            ])),
        );

        assert!(hierarchy.type_implements_trait(&OwnedType::named("User"), &STRUCT));
        assert!(!hierarchy.type_implements_trait(&OwnedType::named("User"), &ENUM));
        assert!(hierarchy.type_implements_trait(&OwnedType::Enum(Vec::new()), &ENUM));
        assert!(!hierarchy.type_implements_trait(&OwnedType::Enum(Vec::new()), &STRUCT));
        assert!(hierarchy.type_implements_trait(&string_literal("id"), &STRING_LITERAL_SUM));
        assert!(hierarchy.type_implements_trait(&string_literal("id"), &LITERAL_SUM));
        assert!(hierarchy.type_implements_trait(&OwnedType::named("TextKeys"), &STRING_LITERAL_SUM));
        assert!(!hierarchy
            .type_implements_trait(&OwnedType::named("MixedLiterals"), &STRING_LITERAL_SUM));
        assert!(hierarchy.type_implements_trait(&OwnedType::named("MixedLiterals"), &LITERAL_SUM));
        assert!(!hierarchy.type_implements_trait(&OwnedType::named("string"), &STRING_LITERAL_SUM));
    }

    #[test]
    fn composites_expose_exactly_their_guaranteed_traits_and_ancestors() {
        let hierarchy = utility_hierarchy();
        let intersection =
            OwnedType::Intersection(vec![OwnedType::named("f32"), OwnedType::named("integer")]);
        let sum = OwnedType::Sum(vec![OwnedType::named("u8"), OwnedType::named("f32")]);

        assert!(hierarchy.type_implements_trait(&intersection, &INTEGER_LITERAL));
        assert!(hierarchy.type_implements_trait(&intersection, &NUMERIC));
        assert!(hierarchy.type_implements_trait(&sum, &NUMERIC));
        assert!(hierarchy.type_implements_trait(&sum, &KEY_TRAIT));
        assert!(!hierarchy.type_implements_trait(&sum, &INTEGER_LITERAL));

        assert!(hierarchy.is_type_compatible(&intersection, "f32"));
        assert!(hierarchy.is_type_compatible(&intersection, "integer"));
        assert!(hierarchy.is_type_compatible(&sum, "number"));
        assert!(!hierarchy.is_type_compatible(&sum, "u8"));
    }

    #[test]
    fn optional_members_change_composite_guarantees() {
        let hierarchy = utility_hierarchy();
        let optional_u8 = OwnedType::Optional(Box::new(OwnedType::named("u8")));
        let sum = OwnedType::Sum(vec![optional_u8.clone(), OwnedType::named("u8")]);
        let intersection =
            OwnedType::Intersection(vec![optional_u8.clone(), OwnedType::named("u8")]);

        assert!(hierarchy.is_type_compatible(&optional_u8, "any"));
        assert!(!hierarchy.is_type_compatible(&optional_u8, "number"));
        assert!(!hierarchy.type_implements_trait(&sum, &NUMERIC));
        assert!(!hierarchy.is_type_compatible(&sum, "number"));
        assert!(hierarchy.type_implements_trait(&intersection, &NUMERIC));
        assert!(hierarchy.is_type_compatible(&intersection, "u8"));

        let optional_never = OwnedType::Optional(Box::new(OwnedType::named("NEVER")));
        assert!(hierarchy.is_type_compatible(&optional_never, "null"));
    }

    #[test]
    fn optional_assignment_checks_present_and_absent_values() {
        let hierarchy = utility_hierarchy();
        let optional_u8 = OwnedType::Optional(Box::new(OwnedType::named("u8")));
        let optional_number = OwnedType::Optional(Box::new(OwnedType::named("number")));
        let optional_string = OwnedType::Optional(Box::new(OwnedType::named("string")));

        assert!(hierarchy.is_assignable_to(&optional_u8, &optional_u8));
        assert!(hierarchy.is_assignable_to(&optional_u8, &optional_number));
        assert!(hierarchy.is_assignable_to(&OwnedType::named("u8"), &optional_u8));
        assert!(hierarchy.is_assignable_to(&OwnedType::named("null"), &optional_u8));
        assert!(!hierarchy.is_assignable_to(&optional_u8, &OwnedType::named("u8")));
        assert!(!hierarchy.is_assignable_to(&optional_string, &optional_u8));

        let explicit_optional =
            OwnedType::Sum(vec![OwnedType::named("null"), OwnedType::named("u8")]);
        assert!(hierarchy.is_assignable_to(&explicit_optional, &optional_number));
    }

    #[test]
    fn named_composites_preserve_the_same_guarantees_as_their_bodies() {
        let mut hierarchy = utility_hierarchy();
        hierarchy.insert_declaration(
            "test",
            "Both",
            TypeDeclarationInfo {
                generic_params: Vec::new(),
                parents: vec![OwnedType::named("f32"), OwnedType::named("integer")],
                body: OwnedType::Intersection(vec![
                    OwnedType::named("f32"),
                    OwnedType::named("integer"),
                ]),
                transparent_alias: false,
            },
        );
        hierarchy.insert_declaration(
            "test",
            "Either",
            TypeDeclarationInfo {
                generic_params: Vec::new(),
                parents: vec![OwnedType::named("any")],
                body: OwnedType::Sum(vec![OwnedType::named("u8"), OwnedType::named("f32")]),
                transparent_alias: false,
            },
        );

        assert!(hierarchy.type_implements_trait(&OwnedType::named("Both"), &INTEGER_LITERAL));
        assert!(hierarchy.is_type_compatible(&OwnedType::named("Both"), "f32"));
        assert!(hierarchy.type_implements_trait(&OwnedType::named("Either"), &NUMERIC));
        assert!(!hierarchy.type_implements_trait(&OwnedType::named("Either"), &INTEGER_LITERAL));
        assert!(hierarchy.is_type_compatible(&OwnedType::named("Either"), "number"));
        assert!(!hierarchy.is_type_compatible(&OwnedType::named("Either"), "u8"));
    }

    #[test]
    fn empty_intersections_normalize_to_never() {
        let mut hierarchy = utility_hierarchy();
        let impossible =
            OwnedType::Intersection(vec![OwnedType::named("u8"), OwnedType::named("string")]);
        assert_eq!(
            hierarchy
                .evaluate_type(&impossible)
                .expect("intersection evaluates"),
            OwnedType::named("NEVER")
        );

        hierarchy.insert_declaration(
            "test",
            "Impossible",
            TypeDeclarationInfo {
                generic_params: Vec::new(),
                parents: vec![OwnedType::named("u8"), OwnedType::named("string")],
                body: impossible,
                transparent_alias: false,
            },
        );
        assert_eq!(
            hierarchy
                .evaluate_type(&OwnedType::named("Impossible"))
                .expect("named intersection evaluates"),
            OwnedType::named("NEVER")
        );
    }

    #[test]
    fn optional_bounds_check_both_cases_and_keep_module_provenance() {
        let mut hierarchy = utility_hierarchy();
        hierarchy.register_module("other", vec![]);
        let alias = |body| TypeDeclarationInfo {
            transparent_alias: true,
            ..declaration(body)
        };
        hierarchy.insert_declaration(
            "other",
            "Opt",
            alias(optional_type(OwnedType::named("bool"))),
        );
        hierarchy.insert_declaration(
            "test",
            "Opt",
            alias(optional_type(OwnedType::named("string"))),
        );
        let optional_bool = optional_type(OwnedType::named("bool"));
        assert!(hierarchy.satisfies_constraint(&optional_bool, "Opt", Some("other")));
        assert!(!hierarchy.satisfies_constraint(&optional_bool, "Opt", Some("test")));
        assert!(hierarchy.satisfies_constraint(&optional_bool, "?bool", Some("test")));
        assert!(hierarchy.satisfies_constraint(&OwnedType::named("bool"), "?bool", Some("test")));
        assert!(hierarchy.satisfies_constraint(&OwnedType::named("null"), "?bool", Some("test")));
        assert!(!hierarchy.satisfies_constraint(&optional_bool, "bool", Some("test")));
        assert!(!hierarchy.satisfies_constraint(
            &OwnedType::named("string"),
            "?bool",
            Some("test")
        ));
        let generic = OwnedType::Generic {
            name: "T".into(),
            constraint: Some("?bool".into()),
            constraint_scope: Some("test".into()),
        };
        assert!(hierarchy.satisfies_constraint(&generic, "Opt", Some("other")));
        assert!(!hierarchy.satisfies_constraint(&generic, "bool", Some("test")));
    }

    #[test]
    fn never_is_a_subtype_of_every_runtime_type_and_satisfies_every_constraint() {
        let hierarchy = utility_hierarchy();
        let never = OwnedType::named("NEVER");

        for target in BUILTIN_TYPES {
            assert!(hierarchy.descends_from_static_type(&never, target));
        }
        for required in BUILTIN_TRAITS {
            assert!(hierarchy.type_implements_trait(&never, required));
        }
        assert!(hierarchy.is_type_compatible(&never, "User"));
        assert!(hierarchy.is_assignable_to(
            &never,
            &OwnedType::Struct(vec![field("id", OwnedType::named("string"))])
        ));
        assert!(!hierarchy.is_type_compatible(&OwnedType::named("User"), "NEVER"));
        assert!(!hierarchy.is_assignable_to(&OwnedType::named("string"), &never));
    }

    #[test]
    fn evaluates_builtin_type_utilities_and_compositions() {
        let mut hierarchy = utility_hierarchy();
        hierarchy.insert_declaration(
            "test",
            "TextKeys",
            declaration(OwnedType::Sum(vec![
                string_literal("id"),
                string_literal("name"),
            ])),
        );
        hierarchy.insert_declaration(
            "test",
            "MixedLiterals",
            declaration(OwnedType::Sum(vec![
                string_literal("ready"),
                OwnedType::Literal(OwnedLiteral::Boolean(true)),
            ])),
        );

        assert_eq!(
            evaluate(&hierarchy, "Keyof", vec![OwnedType::named("User")]),
            OwnedType::Sum(vec![string_literal("id"), string_literal("name")])
        );
        assert_eq!(
            evaluate(
                &hierarchy,
                "Pick",
                vec![OwnedType::named("User"), string_literal("id")],
            ),
            OwnedType::Struct(vec![field("id", OwnedType::named("string"))])
        );
        assert_eq!(
            evaluate(
                &hierarchy,
                "Omit",
                vec![OwnedType::named("User"), string_literal("id")],
            ),
            OwnedType::Struct(vec![field(
                "name",
                OwnedType::Optional(Box::new(OwnedType::named("string"))),
            )])
        );

        let partial = evaluate(&hierarchy, "Partial", vec![OwnedType::named("User")]);
        assert!(matches!(
            &partial,
            OwnedType::Struct(fields)
                if fields.iter().all(|field| matches!(field.ty, OwnedType::Optional(_)))
        ));
        assert_eq!(
            hierarchy
                .evaluate_type(&OwnedType::Named {
                    name: "Complete".to_string(),
                    arguments: vec![partial],
                })
                .expect("Complete should evaluate"),
            OwnedType::Struct(vec![
                field("id", OwnedType::named("string")),
                field("name", OwnedType::named("string")),
            ])
        );

        let optional = OwnedType::Optional(Box::new(OwnedType::named("string")));
        assert_eq!(
            evaluate(&hierarchy, "Required", vec![optional.clone()]),
            OwnedType::named("string")
        );
        assert_eq!(
            evaluate(&hierarchy, "Required", vec![OwnedType::named("string")]),
            OwnedType::named("string"),
            "Required is idempotent"
        );

        let nested = OwnedType::Named {
            name: "Partial".to_string(),
            arguments: vec![OwnedType::Named {
                name: "Pick".to_string(),
                arguments: vec![OwnedType::named("User"), string_literal("id")],
            }],
        };
        assert_eq!(
            hierarchy.evaluate_type(&nested).expect("utilities compose"),
            OwnedType::Struct(vec![field(
                "id",
                OwnedType::Optional(Box::new(OwnedType::named("string"))),
            )])
        );
    }

    #[test]
    fn utilities_over_struct_unions_follow_typescript_semantics() {
        let mut hierarchy = utility_hierarchy();
        hierarchy.insert_declaration(
            "test",
            "A",
            declaration(OwnedType::Struct(vec![
                field("kind", string_literal("a")),
                field("a", OwnedType::named("string")),
            ])),
        );
        hierarchy.insert_declaration(
            "test",
            "B",
            declaration(OwnedType::Struct(vec![
                field("kind", string_literal("b")),
                field("b", OwnedType::named("u8")),
            ])),
        );
        hierarchy.insert_declaration(
            "test",
            "Union",
            declaration(OwnedType::Sum(vec![
                OwnedType::named("A"),
                OwnedType::named("B"),
            ])),
        );
        hierarchy.insert_declaration(
            "test",
            "Combined",
            declaration(OwnedType::Intersection(vec![
                OwnedType::named("Union"),
                OwnedType::named("User"),
            ])),
        );
        let combined = || OwnedType::named("Combined");

        assert_eq!(
            evaluate(&hierarchy, "Omit", vec![combined(), string_literal("a")]),
            OwnedType::Struct(vec![
                field(
                    "kind",
                    OwnedType::Sum(vec![string_literal("a"), string_literal("b")])
                ),
                field("id", OwnedType::named("string")),
                field(
                    "name",
                    OwnedType::Optional(Box::new(OwnedType::named("string")))
                ),
            ])
        );
        assert_eq!(
            evaluate(&hierarchy, "Keyof", vec![OwnedType::named("Union")]),
            OwnedType::Sum(vec![string_literal("kind")])
        );
        assert!(hierarchy
            .evaluate_type(&OwnedType::Named {
                name: "Pick".to_string(),
                arguments: vec![combined(), string_literal("a")],
            })
            .is_err());
        assert!(matches!(
            evaluate(&hierarchy, "Partial", vec![combined()]),
            OwnedType::Sum(variants) if variants.len() == 2
        ));
    }

    #[test]
    fn dict_members_behave_like_struct_index_signatures() {
        let mut hierarchy = utility_hierarchy();
        let dict = OwnedType::Named {
            name: "Dict".to_string(),
            arguments: vec![OwnedType::named("string"), OwnedType::named("u8")],
        };
        hierarchy.insert_declaration(
            "test",
            "Open",
            declaration(OwnedType::Intersection(vec![
                OwnedType::named("User"),
                dict.clone(),
            ])),
        );
        let open = || OwnedType::named("Open");

        assert_eq!(hierarchy.struct_fields(&open()).unwrap(), None);
        assert_eq!(
            hierarchy.struct_shape(&open()).unwrap(),
            Some(StructShape {
                fields: vec![
                    field("id", OwnedType::named("string")),
                    field(
                        "name",
                        OwnedType::Optional(Box::new(OwnedType::named("string")))
                    ),
                ],
                dicts: vec![dict.clone()],
            })
        );
        assert_eq!(
            evaluate(&hierarchy, "Omit", vec![open(), string_literal("id")]),
            OwnedType::Intersection(vec![
                OwnedType::Struct(vec![field(
                    "name",
                    OwnedType::Optional(Box::new(OwnedType::named("string")))
                )]),
                dict.clone(),
            ])
        );
        assert_eq!(
            evaluate(
                &hierarchy,
                "Pick",
                vec![
                    open(),
                    OwnedType::Sum(vec![string_literal("id"), string_literal("extra")])
                ],
            ),
            OwnedType::Struct(vec![
                field("id", OwnedType::named("string")),
                field("extra", OwnedType::named("u8")),
            ])
        );
        assert_eq!(
            evaluate(&hierarchy, "Keyof", vec![open()]),
            OwnedType::Sum(vec![
                string_literal("id"),
                string_literal("name"),
                OwnedType::named("string"),
            ])
        );
        assert!(matches!(
            evaluate(&hierarchy, "Partial", vec![open()]),
            OwnedType::Intersection(items) if items.len() == 2 && items[1] == dict
        ));
        assert_eq!(evaluate(&hierarchy, "Partial", vec![dict.clone()]), dict);
    }

    #[test]
    fn pick_and_omit_reject_unknown_struct_keys() {
        let hierarchy = utility_hierarchy();

        for utility in ["Pick", "Omit"] {
            let error = hierarchy
                .evaluate_type(&OwnedType::Named {
                    name: utility.to_string(),
                    arguments: vec![OwnedType::named("User"), string_literal("missing")],
                })
                .expect_err("unknown keys must be rejected");
            assert_eq!(
                error.to_string(),
                format!(
                    "Type utility '{utility}' cannot select unknown field 'missing' from 'test::User'."
                )
            );
        }
    }

    fn utility_hierarchy() -> TypeHierarchy {
        let mut hierarchy = TypeHierarchy::default();
        hierarchy.set_current_module("test");
        hierarchy.register_module("test", Vec::new());
        for semantic_type in BUILTIN_TYPES {
            hierarchy.insert_semantic_type(semantic_type);
        }
        hierarchy.insert_declaration(
            "test",
            "User",
            declaration(OwnedType::Struct(vec![
                field("id", OwnedType::named("string")),
                field(
                    "name",
                    OwnedType::Optional(Box::new(OwnedType::named("string"))),
                ),
            ])),
        );
        hierarchy
    }

    fn declaration(body: OwnedType) -> TypeDeclarationInfo {
        TypeDeclarationInfo {
            generic_params: Vec::new(),
            parents: match &body {
                OwnedType::Struct(_) => vec![OwnedType::named("Dict")],
                OwnedType::Sum(_) => vec![OwnedType::named("any")],
                _ => vec![body.clone()],
            },
            body,
            transparent_alias: false,
        }
    }

    fn field(name: &str, ty: OwnedType) -> OwnedField {
        OwnedField {
            name: name.to_string(),
            ty,
            documentation: None,
        }
    }

    fn string_literal(value: &str) -> OwnedType {
        OwnedType::Literal(OwnedLiteral::String(value.to_string()))
    }

    fn evaluate(hierarchy: &TypeHierarchy, name: &str, arguments: Vec<OwnedType>) -> OwnedType {
        hierarchy
            .evaluate_type(&OwnedType::Named {
                name: name.to_string(),
                arguments,
            })
            .expect("utility should evaluate")
    }

    fn generic(name: &str) -> GenericParameterInfo {
        GenericParameterInfo {
            name: name.to_string(),
            constraint: None,
            constraint_scope: None,
        }
    }
}
