//! Strict placeholder templates used in task prompts and workflow mappings.
//!
//! Syntax is deliberately tiny: `${{ inputs.ticket }}`,
//! `${{ steps.plan.output }}` or `${{ steps.plan.output.plan }}`. A whole-string
//! placeholder preserves the referenced JSON type; placeholders embedded in
//! surrounding text must resolve to scalars. Write `$${{` for a literal `${{`.
//! There is no expression evaluation.

use std::collections::BTreeMap;

use serde_json::Value;
use thiserror::Error;

/// A parsed template string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template {
    /// Literal and placeholder segments in source order.
    pub parts: Vec<TemplatePart>,
}

/// One segment of a parsed template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemplatePart {
    /// Literal text with escapes resolved.
    Literal(String),
    /// A `${{ ... }}` placeholder.
    Placeholder(Placeholder),
}

/// A parsed placeholder expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placeholder {
    /// Original trimmed text inside the braces.
    pub raw: String,
    /// Parsed reference path.
    pub path: TemplatePath,
}

/// A reference to workflow inputs or a completed step's output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemplatePath {
    /// `inputs` followed by optional field/index segments.
    Inputs {
        /// Field or array-index segments below the inputs object.
        fields: Vec<String>,
    },
    /// `steps.<id>.output` followed by optional field/index segments.
    StepOutput {
        /// Referenced step identifier.
        step_id: String,
        /// Field or array-index segments below the step output.
        fields: Vec<String>,
    },
}

/// Errors produced while parsing or rendering a template.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TemplateError {
    /// A `${{` has no matching `}}`.
    #[error("unclosed template expression starting at byte {0}")]
    Unclosed(usize),
    /// A placeholder contains only whitespace.
    #[error("empty template expression")]
    Empty,
    /// A path has invalid syntax or a missing `.output` segment.
    #[error("invalid template path `{0}` (expected `inputs...` or `steps.<id>.output...`)")]
    InvalidPath(String),
    /// A path starts with something other than `inputs` or `steps`.
    #[error("unknown template root in `{0}` (expected `inputs` or `steps.<id>.output`)")]
    UnknownRoot(String),
    /// A referenced value does not exist in the provided inputs or step outputs.
    #[error("missing template value at `{0}`")]
    Missing(String),
    /// A non-scalar value was used inside a larger string.
    #[error("cannot embed non-scalar value at `{0}` inside a string")]
    NonScalar(String),
}

impl TemplatePath {
    fn parse(raw: &str) -> Result<Self, TemplateError> {
        let segments: Vec<&str> = raw.split('.').collect();
        if segments.iter().any(|segment| !is_path_segment(segment)) {
            return Err(TemplateError::InvalidPath(raw.to_owned()));
        }

        match segments.first().copied() {
            Some("inputs") => Ok(Self::Inputs {
                fields: segments[1..].iter().map(|s| (*s).to_owned()).collect(),
            }),
            Some("steps") => {
                if segments.len() < 3
                    || segments[1].is_empty()
                    || segments[2] != "output"
                    || !is_path_segment(segments[1])
                {
                    return Err(TemplateError::InvalidPath(raw.to_owned()));
                }
                Ok(Self::StepOutput {
                    step_id: segments[1].to_owned(),
                    fields: segments[3..].iter().map(|s| (*s).to_owned()).collect(),
                })
            }
            _ => Err(TemplateError::UnknownRoot(raw.to_owned())),
        }
    }

    /// Render the canonical path string, used in diagnostics.
    pub fn display_path(&self) -> String {
        match self {
            Self::Inputs { fields } => {
                let suffix = fields
                    .iter()
                    .map(|field| format!(".{field}"))
                    .collect::<String>();
                format!("inputs{suffix}")
            }
            Self::StepOutput { step_id, fields } => {
                let suffix = fields
                    .iter()
                    .map(|field| format!(".{field}"))
                    .collect::<String>();
                format!("steps.{step_id}.output{suffix}")
            }
        }
    }

    /// Resolve this path against concrete workflow inputs and step outputs.
    pub fn resolve(
        &self,
        inputs: &Value,
        steps: &BTreeMap<String, Value>,
    ) -> Result<Value, TemplateError> {
        let (mut current, fields, mut path) = match self {
            Self::Inputs { fields } => (inputs, fields, "inputs".to_owned()),
            Self::StepOutput { step_id, fields } => {
                let output = steps
                    .get(step_id)
                    .ok_or_else(|| TemplateError::Missing(format!("steps.{step_id}.output")))?;
                (output, fields, format!("steps.{step_id}.output"))
            }
        };

        for field in fields {
            path.push('.');
            path.push_str(field);
            current = match current {
                Value::Object(map) => map
                    .get(field)
                    .ok_or_else(|| TemplateError::Missing(path.clone()))?,
                Value::Array(items) => {
                    let index: usize = field
                        .parse()
                        .map_err(|_| TemplateError::Missing(path.clone()))?;
                    items
                        .get(index)
                        .ok_or_else(|| TemplateError::Missing(path.clone()))?
                }
                _ => return Err(TemplateError::Missing(path.clone())),
            };
        }

        Ok(current.clone())
    }
}

fn is_path_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

impl Template {
    /// Parse a template string. Literal text without placeholders is valid.
    pub fn parse(input: &str) -> Result<Self, TemplateError> {
        let mut parts = Vec::new();
        let mut literal = String::new();
        let mut index = 0;

        while index < input.len() {
            let rest = &input[index..];
            if rest.strip_prefix("$${{").is_some() {
                literal.push_str("${{");
                index += 4;
            } else if let Some(after_open) = rest.strip_prefix("${{") {
                let Some(relative_end) = after_open.find("}}") else {
                    return Err(TemplateError::Unclosed(index));
                };
                let end = index + 3 + relative_end;
                let raw = input[index + 3..end].trim();
                if raw.is_empty() {
                    return Err(TemplateError::Empty);
                }
                let path = TemplatePath::parse(raw)?;
                if !literal.is_empty() {
                    parts.push(TemplatePart::Literal(std::mem::take(&mut literal)));
                }
                parts.push(TemplatePart::Placeholder(Placeholder {
                    raw: raw.to_owned(),
                    path,
                }));
                index = end + 2;
            } else {
                let ch = rest.chars().next().expect("rest is non-empty");
                literal.push(ch);
                index += ch.len_utf8();
            }
        }

        if !literal.is_empty() || parts.is_empty() {
            parts.push(TemplatePart::Literal(literal));
        }

        Ok(Self { parts })
    }

    /// Iterate over placeholders in source order.
    pub fn placeholders(&self) -> impl Iterator<Item = &Placeholder> {
        self.parts.iter().filter_map(|part| match part {
            TemplatePart::Literal(_) => None,
            TemplatePart::Placeholder(placeholder) => Some(placeholder),
        })
    }

    /// Return the placeholder when the entire template is a single placeholder.
    pub fn single_placeholder(&self) -> Option<&Placeholder> {
        match self.parts.as_slice() {
            [TemplatePart::Placeholder(placeholder)] => Some(placeholder),
            _ => None,
        }
    }

    /// Render the template into a string. Embedded placeholders must be scalars.
    pub fn render_string(
        &self,
        inputs: &Value,
        steps: &BTreeMap<String, Value>,
    ) -> Result<String, TemplateError> {
        let mut output = String::new();
        for part in &self.parts {
            match part {
                TemplatePart::Literal(text) => output.push_str(text),
                TemplatePart::Placeholder(placeholder) => {
                    let value = placeholder.path.resolve(inputs, steps)?;
                    match value {
                        Value::String(text) => output.push_str(&text),
                        Value::Number(number) => output.push_str(&number.to_string()),
                        Value::Bool(boolean) => {
                            output.push_str(if boolean { "true" } else { "false" });
                        }
                        Value::Null => output.push_str("null"),
                        Value::Array(_) | Value::Object(_) => {
                            return Err(TemplateError::NonScalar(placeholder.raw.clone()));
                        }
                    }
                }
            }
        }
        Ok(output)
    }
}

/// Render a JSON value by recursively rendering every string it contains.
///
/// A string that consists of exactly one placeholder keeps the referenced
/// JSON value's type. All other strings are rendered as text.
pub fn render_value(
    template: &Value,
    inputs: &Value,
    steps: &BTreeMap<String, Value>,
) -> Result<Value, TemplateError> {
    match template {
        Value::String(text) => {
            let parsed = Template::parse(text)?;
            if let Some(placeholder) = parsed.single_placeholder() {
                return placeholder.path.resolve(inputs, steps);
            }
            Ok(Value::String(parsed.render_string(inputs, steps)?))
        }
        Value::Array(items) => items
            .iter()
            .map(|item| render_value(item, inputs, steps))
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array),
        Value::Object(map) => map
            .iter()
            .map(|(key, value)| Ok((key.clone(), render_value(value, inputs, steps)?)))
            .collect::<Result<serde_json::Map<String, Value>, _>>()
            .map(Value::Object),
        other => Ok(other.clone()),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn steps() -> BTreeMap<String, Value> {
        BTreeMap::from([(
            "plan".to_owned(),
            json!({"plan": "step one", "items": ["a", "b"], "count": 2}),
        )])
    }

    #[test]
    fn parses_whole_and_embedded_placeholders() {
        let template = Template::parse("Ticket: ${{ inputs.ticket }}").unwrap();
        assert_eq!(template.placeholders().count(), 1);
        assert!(template.single_placeholder().is_none());

        let whole = Template::parse("${{ inputs.ticket }}").unwrap();
        assert_eq!(whole.single_placeholder().unwrap().raw, "inputs.ticket");
    }

    #[test]
    fn parses_step_output_paths() {
        let template = Template::parse("${{ steps.plan.output.items.0 }}").unwrap();
        let placeholder = template.single_placeholder().unwrap();
        assert_eq!(
            placeholder.path,
            TemplatePath::StepOutput {
                step_id: "plan".to_owned(),
                fields: vec!["items".to_owned(), "0".to_owned()],
            }
        );
    }

    #[test]
    fn whole_placeholder_preserves_json_type() {
        let inputs = json!({"ticket": {"id": 7}, "flags": [true, false]});
        let rendered = render_value(
            &json!({"ticket": "${{ inputs.ticket }}", "flags": "${{ inputs.flags }}"}),
            &inputs,
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(
            rendered,
            json!({"ticket": {"id": 7}, "flags": [true, false]})
        );
    }

    #[test]
    fn embedded_placeholders_render_scalars_and_literals() {
        let inputs = json!({"ticket": "GRU-1"});
        let rendered = render_value(
            &json!("Work on ${{ inputs.ticket }} ($${{ literal }})"),
            &inputs,
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(rendered, json!("Work on GRU-1 (${{ literal }})"));
    }

    #[test]
    fn resolves_nested_step_output_fields_and_indices() {
        let inputs = json!({});
        let steps = steps();
        let rendered = render_value(
            &json!({
                "first": "${{ steps.plan.output.items.0 }}",
                "count": "${{ steps.plan.output.count }}",
            }),
            &inputs,
            &steps,
        )
        .unwrap();
        assert_eq!(rendered, json!({"first": "a", "count": 2}));
    }

    #[test]
    fn rejects_non_scalar_embedded_in_string() {
        let inputs = json!({"obj": {"a": 1}});
        let err = render_value(
            &json!("value: ${{ inputs.obj }}"),
            &inputs,
            &BTreeMap::new(),
        )
        .unwrap_err();
        assert!(matches!(err, TemplateError::NonScalar(_)));
    }

    #[test]
    fn reports_structural_errors() {
        assert!(matches!(
            Template::parse("${{ inputs.x"),
            Err(TemplateError::Unclosed(_))
        ));
        assert!(matches!(
            Template::parse("${{  }}"),
            Err(TemplateError::Empty)
        ));
        assert!(matches!(
            Template::parse("${{ steps.plan }}"),
            Err(TemplateError::InvalidPath(_))
        ));
        assert!(matches!(
            Template::parse("${{ env.HOME }}"),
            Err(TemplateError::UnknownRoot(_))
        ));
        assert!(matches!(
            Template::parse("${{ inputs..x }}"),
            Err(TemplateError::InvalidPath(_))
        ));
    }

    #[test]
    fn missing_paths_are_errors() {
        let err = render_value(
            &json!("${{ steps.plan.output.nope }}"),
            &json!({}),
            &steps(),
        )
        .unwrap_err();
        assert_eq!(
            err,
            TemplateError::Missing("steps.plan.output.nope".to_owned())
        );

        let err =
            render_value(&json!("${{ steps.absent.output }}"), &json!({}), &steps()).unwrap_err();
        assert_eq!(
            err,
            TemplateError::Missing("steps.absent.output".to_owned())
        );
    }
}
