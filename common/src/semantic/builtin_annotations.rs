use crate::semantic::{
    XenoConstraint,
    ANNOTATION,
    ANY,
    BOOL_LITERAL,
    EXPRESSION,
    HAS_LENGTH,
    IDENTIFIER,
    INTEGER_LITERAL,
    LITERAL,
    NUMBER_LITERAL,
    NUMERIC,
    REGEX_LITERAL,
    STRING,
    STRING_LITERAL,
    TYPE_REFERENCE,
    U64,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum XenoAnnotationKind {
    Transformation,
    Validation,
    ComplexValidation,
    Meta,
}

#[derive(Debug)]
pub struct XenoParam {
    pub name: &'static str,
    pub constraint: XenoConstraint,
    /// Optional written parameters must follow all required parameters.
    pub optional: bool,
}

#[derive(Debug)]
pub struct XenoAnnotation {
    pub name: &'static str,
    pub documentation: Option<&'static str>,
    pub kind: XenoAnnotationKind,
    /// Parameter zero is the implicit annotated value. Remaining parameters
    /// correspond to arguments written inside the annotation parentheses.
    pub params: &'static [&'static XenoParam],
    /// Repeats the final parameter for additional arguments.
    pub variadic: bool,
}

impl XenoAnnotation {
    pub fn target_parameter(&self) -> Option<&'static XenoParam> {
        self.params.first().copied()
    }

    pub fn explicit_parameters(&self) -> &'static [&'static XenoParam] {
        self.params.get(1..).unwrap_or(&[])
    }

    pub fn parameter_at(&self, index: usize) -> Option<&'static XenoParam> {
        let params = self.explicit_parameters();
        params.get(index).copied().or_else(|| {
            if self.variadic {
                params.last().copied()
            } else {
                None
            }
        })
    }
}

pub static ANY_TARGET_PARAM: XenoParam = XenoParam {
    name: "self",
    constraint: XenoConstraint::Type(&ANY),
    optional: false,
};
pub static NUMERIC_TARGET_PARAM: XenoParam = XenoParam {
    name: "self",
    constraint: XenoConstraint::Trait(&NUMERIC),
    optional: false,
};
pub static HAS_LENGTH_TARGET_PARAM: XenoParam = XenoParam {
    name: "self",
    constraint: XenoConstraint::Trait(&HAS_LENGTH),
    optional: false,
};
pub static STRING_TARGET_PARAM: XenoParam = XenoParam {
    name: "self",
    constraint: XenoConstraint::Type(&STRING),
    optional: false,
};
pub static NUMBER_VALUE_PARAM: XenoParam = XenoParam {
    name: "value",
    constraint: XenoConstraint::Trait(&NUMBER_LITERAL),
    optional: false,
};
pub static INTEGER_VALUE_PARAM: XenoParam = XenoParam {
    name: "value",
    constraint: XenoConstraint::Trait(&INTEGER_LITERAL),
    optional: false,
};
/// A value of the annotated type, e.g. `u8 @max(200)` but not `u8 @max(300)`.
pub static TARGET_VALUE_PARAM: XenoParam = XenoParam {
    name: "value",
    constraint: XenoConstraint::Target,
    optional: false,
};
pub static LENGTH_VALUE_PARAM: XenoParam = XenoParam {
    name: "value",
    constraint: XenoConstraint::Type(&U64),
    optional: false,
};
pub static REGEX_PATTERN_PARAM: XenoParam = XenoParam {
    name: "pattern",
    constraint: XenoConstraint::Trait(&REGEX_LITERAL),
    optional: false,
};
pub static EXPRESSION_VALUE_PARAM: XenoParam = XenoParam {
    name: "value",
    constraint: XenoConstraint::Trait(&EXPRESSION),
    optional: false,
};
pub static CONDITION_PARAM: XenoParam = XenoParam {
    name: "condition",
    constraint: XenoConstraint::Trait(&EXPRESSION),
    optional: false,
};

static USETYPE_PARAM: XenoParam = XenoParam {
    name: "type",
    constraint: XenoConstraint::Trait(&EXPRESSION),
    optional: false,
};

/// Registered by every generator plugin under its own namespace.
pub static USETYPE: XenoAnnotation = XenoAnnotation {
    name: "usetype",
    documentation: Some(
        "Replaces the declaration with another type in this target only. A type argument is mapped like any other type; a string literal is emitted verbatim as target code.",
    ),
    kind: XenoAnnotationKind::Meta,
    params: &[&ANY_TARGET_PARAM, &USETYPE_PARAM],
    variadic: false,
};

/// The argument of a declaration's `@{namespace}::usetype(...)`.
pub fn use_type_override<'a>(
    annotations: &'a [crate::parser::Annotation],
    namespace: &str,
    source: &str,
) -> Option<&'a crate::parser::Expr> {
    let name = format!("{namespace}::{}", annotation_names::USETYPE);
    annotations
        .iter()
        .find(|annotation| annotation.ident.text(source) == name)?
        .params
        .first()
}

pub static MIN: XenoAnnotation = XenoAnnotation {
    name: "min",
    documentation: Some("Specifies the minimum value for a numeric type."),
    kind: XenoAnnotationKind::Validation,
    params: &[&NUMERIC_TARGET_PARAM, &TARGET_VALUE_PARAM],
    variadic: false,
};

pub static MAX: XenoAnnotation = XenoAnnotation {
    name: "max",
    documentation: Some("Specifies the maximum value for a numeric type."),
    kind: XenoAnnotationKind::Validation,
    params: &[&NUMERIC_TARGET_PARAM, &TARGET_VALUE_PARAM],
    variadic: false,
};

pub static GT: XenoAnnotation = XenoAnnotation {
    name: "gt",
    documentation: Some("Specifies that some numeric value must be greater than the parameter."),
    kind: XenoAnnotationKind::Validation,
    params: &[&NUMERIC_TARGET_PARAM, &TARGET_VALUE_PARAM],
    variadic: false,
};

pub static LT: XenoAnnotation = XenoAnnotation {
    name: "lt",
    documentation: Some("Specifies that some numeric value must be less than the parameter."),
    kind: XenoAnnotationKind::Validation,
    params: &[&NUMERIC_TARGET_PARAM, &TARGET_VALUE_PARAM],
    variadic: false,
};

pub static MULTIPLEOF: XenoAnnotation = XenoAnnotation {
    name: "multipleof",
    documentation: Some(
        "Requires a numeric value to be an integer multiple of a positive increment. Integer and decimal increments are supported, e.g. `0.1` for tenth increments.",
    ),
    kind: XenoAnnotationKind::Validation,
    params: &[&NUMERIC_TARGET_PARAM, &TARGET_VALUE_PARAM],
    variadic: false,
};

pub static LEN: XenoAnnotation = XenoAnnotation {
    name: "len",
    documentation: Some("Specifies the exact length for a string or list type."),
    kind: XenoAnnotationKind::Validation,
    params: &[&HAS_LENGTH_TARGET_PARAM, &LENGTH_VALUE_PARAM],
    variadic: false,
};

pub static MINLEN: XenoAnnotation = XenoAnnotation {
    name: "minlen",
    documentation: Some("Specifies the minimum length for a string or list type."),
    kind: XenoAnnotationKind::Validation,
    params: &[&HAS_LENGTH_TARGET_PARAM, &LENGTH_VALUE_PARAM],
    variadic: false,
};

pub static MAXLEN: XenoAnnotation = XenoAnnotation {
    name: "maxlen",
    documentation: Some("Specifies the maximum length for a string or list type."),
    kind: XenoAnnotationKind::Validation,
    params: &[&HAS_LENGTH_TARGET_PARAM, &LENGTH_VALUE_PARAM],
    variadic: false,
};

pub static MATCH: XenoAnnotation = XenoAnnotation {
    name: "match",
    documentation: Some(
        "Requires a string or a type derived from string to match one regular expression.",
    ),
    kind: XenoAnnotationKind::Validation,
    params: &[&STRING_TARGET_PARAM, &REGEX_PATTERN_PARAM],
    variadic: false,
};

pub static DEPRECATED: XenoAnnotation = XenoAnnotation {
    name: "deprecated",
    documentation: Some(
        "Marks a type declaration as deprecated metadata. Accepts an optional string literal reason and does not affect runtime validation.",
    ),
    kind: XenoAnnotationKind::Meta,
    params: &[&ANY_TARGET_PARAM, &DEPRECATION_REASON_PARAM],
    variadic: false,
};

pub static DEPRECATION_REASON_PARAM: XenoParam = XenoParam {
    name: "reason",
    constraint: XenoConstraint::Trait(&STRING_LITERAL),
    optional: true,
};

pub static DEFAULT: XenoAnnotation = XenoAnnotation {
    name: "default",
    documentation: Some(
        "Declares a non-null default value as metadata. Accepts a literal or a list or struct value of the annotated type such as `[]` or `{}`. Rejects `null` even for nullable types; use `@defaultIfMissing(null)` instead. Does not change source type compatibility; targets applying the default remove outer nullability.",
    ),
    kind: XenoAnnotationKind::Meta,
    params: &[&ANY_TARGET_PARAM, &DEFAULT_VALUE_PARAM],
    variadic: false,
};

pub static DEFAULT_VALUE_PARAM: XenoParam = XenoParam {
    name: "value",
    constraint: XenoConstraint::Target,
    optional: false,
};

pub static DEFAULT_IF_MISSING: XenoAnnotation = XenoAnnotation {
    name: "defaultIfMissing",
    documentation: Some(
        "Supplies a default only when a field is absent, preserving the annotated type's nullability. Explicit null remains valid for nullable types. Accepts the same typed values as `@default` and does not change source type compatibility. For non-nullable types, use `@default` instead.",
    ),
    kind: XenoAnnotationKind::Meta,
    params: &[&ANY_TARGET_PARAM, &DEFAULT_VALUE_PARAM],
    variadic: false,
};

pub static IF: XenoAnnotation = XenoAnnotation {
    name: "if",
    documentation: Some("Applies or removes **validation** depending on the condition."),
    kind: XenoAnnotationKind::ComplexValidation,
    params: &[&ANY_TARGET_PARAM, &CONDITION_PARAM, &EXPRESSION_VALUE_PARAM],
    variadic: false,
};

pub static ELSEIF : XenoAnnotation = XenoAnnotation {
	name: "elseif",
	documentation: Some("Applies or removes validation depending on the condition, used after an `@if` or another `@elseif`."),
	kind: XenoAnnotationKind::ComplexValidation,
	params: &[&ANY_TARGET_PARAM, &CONDITION_PARAM, &EXPRESSION_VALUE_PARAM],
    variadic: false,
};

pub static ELSE: XenoAnnotation = XenoAnnotation {
    name: "else",
    documentation: Some(
        "Applies validation if previous `@if` and `@elseif` conditions were not met.",
    ),
    kind: XenoAnnotationKind::ComplexValidation,
    params: &[&ANY_TARGET_PARAM, &EXPRESSION_VALUE_PARAM],
    variadic: false,
};

pub static BUILTIN_ANNOTATIONS: &[&XenoAnnotation] = &[
    &MIN,
    &MAX,
    &GT,
    &LT,
    &MULTIPLEOF,
    &LEN,
    &MINLEN,
    &MAXLEN,
    &MATCH,
    &DEPRECATED,
    &DEFAULT,
    &DEFAULT_IF_MISSING,
    &IF,
    &ELSEIF,
    &ELSE,
];

// Re-export the basic parameter traits from this module's API surface. These
// aliases also keep the trait vocabulary discoverable beside annotations.
pub static STRING_VALUE_PARAM: XenoParam = XenoParam {
    name: "value",
    constraint: XenoConstraint::Trait(&STRING_LITERAL),
    optional: false,
};
pub static BOOL_VALUE_PARAM: XenoParam = XenoParam {
    name: "value",
    constraint: XenoConstraint::Trait(&BOOL_LITERAL),
    optional: false,
};
pub static LITERAL_VALUE_PARAM: XenoParam = XenoParam {
    name: "value",
    constraint: XenoConstraint::Trait(&LITERAL),
    optional: false,
};
pub static IDENTIFIER_VALUE_PARAM: XenoParam = XenoParam {
    name: "value",
    constraint: XenoConstraint::Trait(&IDENTIFIER),
    optional: false,
};
pub static TYPE_VALUE_PARAM: XenoParam = XenoParam {
    name: "value",
    constraint: XenoConstraint::Trait(&TYPE_REFERENCE),
    optional: false,
};
pub static ANNOTATION_VALUE_PARAM: XenoParam = XenoParam {
    name: "value",
    constraint: XenoConstraint::Trait(&ANNOTATION),
    optional: false,
};

/// Source annotation names for lookup and pattern matching. The declarations own the spellings.
pub mod annotation_names {
    pub const USETYPE: &str = super::USETYPE.name;
    pub const MIN: &str = super::MIN.name;
    pub const MAX: &str = super::MAX.name;
    pub const GT: &str = super::GT.name;
    pub const LT: &str = super::LT.name;
    pub const MULTIPLEOF: &str = super::MULTIPLEOF.name;
    pub const LEN: &str = super::LEN.name;
    pub const MINLEN: &str = super::MINLEN.name;
    pub const MAXLEN: &str = super::MAXLEN.name;
    pub const MATCH: &str = super::MATCH.name;
    pub const DEPRECATED: &str = super::DEPRECATED.name;
    pub const DEFAULT: &str = super::DEFAULT.name;
    pub const DEFAULT_IF_MISSING: &str = super::DEFAULT_IF_MISSING.name;
    pub const IF: &str = super::IF.name;
    pub const ELSEIF: &str = super::ELSEIF.name;
    pub const ELSE: &str = super::ELSE.name;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn implicit_target_is_excluded_from_written_parameters() {
        assert!(matches!(
            MATCH.target_parameter().map(|parameter| parameter.constraint),
            Some(XenoConstraint::Type(required)) if std::ptr::eq(required, &STRING)
        ));
        assert_eq!(MATCH.explicit_parameters().len(), 1);
        assert_eq!(
            MATCH.parameter_at(0).map(|parameter| parameter.name),
            Some("pattern")
        );
        assert!(MATCH.parameter_at(1).is_none());
    }

    #[test]
    fn variadic_lookup_repeats_only_the_last_written_parameter() {
        static VARIADIC: XenoAnnotation = XenoAnnotation {
            name: "variadic",
            documentation: None,
            kind: XenoAnnotationKind::Meta,
            params: &[&ANY_TARGET_PARAM, &STRING_VALUE_PARAM],
            variadic: true,
        };

        assert_eq!(
            VARIADIC.parameter_at(3).map(|parameter| parameter.name),
            Some("value")
        );
    }
}
