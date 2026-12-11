use std::collections::{BTreeMap, HashMap, HashSet};

use agent_client_protocol::schema::v1::{
    CreateElicitationRequest, CreateElicitationResponse, ElicitationAcceptAction,
    ElicitationAction, ElicitationContentValue, ElicitationMode, ElicitationPropertySchema,
    MultiSelectItems,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestionOption {
    pub value: String,
    pub label: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum QuestionFieldKind {
    SingleSelect {
        options: Vec<QuestionOption>,
        default_value: Option<String>,
    },
    MultiSelect {
        options: Vec<QuestionOption>,
        min_items: Option<u64>,
        max_items: Option<u64>,
        default_value: Vec<String>,
    },
    Boolean {
        default_value: Option<bool>,
    },
    Text {
        default_value: Option<String>,
        min_length: Option<u64>,
        max_length: Option<u64>,
    },
    Number {
        default_value: Option<String>,
        minimum: Option<f64>,
        maximum: Option<f64>,
    },
    Integer {
        default_value: Option<String>,
        minimum: Option<i64>,
        maximum: Option<i64>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct QuestionField {
    pub name: String,
    pub label: String,
    pub description: Option<String>,
    pub required: bool,
    pub kind: QuestionFieldKind,
}

#[derive(Debug, Clone)]
pub enum ParsedElicitation {
    Form {
        title: String,
        message: String,
        fields: Vec<QuestionField>,
    },
    Url {
        title: String,
        message: String,
        elicitation_id: String,
        url: String,
    },
    Unsupported,
}

#[derive(Debug, Clone, PartialEq)]
pub enum QuestionAnswerValue {
    Text(String),
    Bool(bool),
    Multi(Vec<String>),
}

#[derive(Debug, Clone)]
pub struct FollowUpSessionState {
    pub request_id: String,
    pub title: String,
    pub message: String,
    pub fields: Vec<QuestionField>,
    pub active_field_idx: usize,
    pub answers: HashMap<String, QuestionAnswerValue>,
    pub error: Option<String>,
}

pub fn parse_elicitation_request(request: &CreateElicitationRequest) -> ParsedElicitation {
    match &request.mode {
        ElicitationMode::Url(url_mode) => ParsedElicitation::Url {
            title: "Action required in browser".to_string(),
            message: request.message.clone(),
            elicitation_id: url_mode.elicitation_id.0.to_string(),
            url: url_mode.url.clone(),
        },
        ElicitationMode::Form(form_mode) => {
            let schema = &form_mode.requested_schema;
            let required: HashSet<&str> = schema
                .required
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .map(String::as_str)
                .collect();
            let mut fields = Vec::new();
            for (name, prop) in &schema.properties {
                fields.push(parse_property(name, prop, required.contains(name.as_str())));
            }
            ParsedElicitation::Form {
                title: schema
                    .title
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Follow-up input requested")
                    .to_string(),
                message: request.message.clone(),
                fields,
            }
        }
        _ => ParsedElicitation::Unsupported,
    }
}

fn parse_property(
    name: &str,
    prop: &ElicitationPropertySchema,
    required: bool,
) -> QuestionField {
    match prop {
        ElicitationPropertySchema::Boolean(b) => QuestionField {
            name: name.to_string(),
            label: b
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(name)
                .to_string(),
            description: b.description.clone(),
            required,
            kind: QuestionFieldKind::Boolean {
                default_value: b.default,
            },
        },
        ElicitationPropertySchema::Integer(i) => QuestionField {
            name: name.to_string(),
            label: i
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(name)
                .to_string(),
            description: i.description.clone(),
            required,
            kind: QuestionFieldKind::Integer {
                default_value: i.default.map(|v| v.to_string()),
                minimum: i.minimum,
                maximum: i.maximum,
            },
        },
        ElicitationPropertySchema::Number(n) => QuestionField {
            name: name.to_string(),
            label: n
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(name)
                .to_string(),
            description: n.description.clone(),
            required,
            kind: QuestionFieldKind::Number {
                default_value: n.default.map(|v| v.to_string()),
                minimum: n.minimum,
                maximum: n.maximum,
            },
        },
        ElicitationPropertySchema::Array(m) => {
            let options = match &m.items {
                MultiSelectItems::String(u) => u
                    .values
                    .iter()
                    .map(|v| QuestionOption {
                        value: v.clone(),
                        label: v.clone(),
                        description: None,
                    })
                    .collect(),
                MultiSelectItems::Titled(t) => t
                    .options
                    .iter()
                    .map(|opt| QuestionOption {
                        value: opt.value.clone(),
                        label: opt.title.clone(),
                        description: opt.description.clone(),
                    })
                    .collect(),
                _ => Vec::new(),
            };
            QuestionField {
                name: name.to_string(),
                label: m
                    .title
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(name)
                    .to_string(),
                description: m.description.clone(),
                required,
                kind: QuestionFieldKind::MultiSelect {
                    options,
                    min_items: m.min_items,
                    max_items: m.max_items,
                    default_value: m.default.clone().unwrap_or_default(),
                },
            }
        }
        ElicitationPropertySchema::String(s) => {
            let label = s
                .title
                .as_deref()
                .map(str::trim)
                .filter(|st| !st.is_empty())
                .unwrap_or(name)
                .to_string();
            let options: Vec<QuestionOption> = if let Some(one_of) = &s.one_of {
                one_of
                    .iter()
                    .map(|opt| QuestionOption {
                        value: opt.value.clone(),
                        label: opt.title.clone(),
                        description: opt.description.clone(),
                    })
                    .collect()
            } else if let Some(en) = &s.enum_values {
                en.iter()
                    .map(|v| QuestionOption {
                        value: v.clone(),
                        label: v.clone(),
                        description: None,
                    })
                    .collect()
            } else {
                Vec::new()
            };
            if !options.is_empty() {
                QuestionField {
                    name: name.to_string(),
                    label,
                    description: s.description.clone(),
                    required,
                    kind: QuestionFieldKind::SingleSelect {
                        options,
                        default_value: s.default.clone(),
                    },
                }
            } else {
                QuestionField {
                    name: name.to_string(),
                    label,
                    description: s.description.clone(),
                    required,
                    kind: QuestionFieldKind::Text {
                        default_value: s.default.clone(),
                        min_length: s.min_length.map(u64::from),
                        max_length: s.max_length.map(u64::from),
                    },
                }
            }
        }
        _ => QuestionField {
            name: name.to_string(),
            label: name.to_string(),
            description: None,
            required,
            kind: QuestionFieldKind::Text {
                default_value: None,
                min_length: None,
                max_length: None,
            },
        },
    }
}

impl FollowUpSessionState {
    pub fn new(
        request_id: String,
        title: String,
        message: String,
        fields: Vec<QuestionField>,
    ) -> Self {
        let mut answers = HashMap::new();
        for field in &fields {
            match &field.kind {
                QuestionFieldKind::MultiSelect { default_value, .. } => {
                    answers.insert(
                        field.name.clone(),
                        QuestionAnswerValue::Multi(default_value.clone()),
                    );
                }
                QuestionFieldKind::Boolean { default_value } => {
                    if let Some(b) = default_value {
                        answers.insert(field.name.clone(), QuestionAnswerValue::Bool(*b));
                    }
                }
                QuestionFieldKind::SingleSelect {
                    options,
                    default_value,
                } => {
                    if let Some(def) = default_value {
                        answers.insert(field.name.clone(), QuestionAnswerValue::Text(def.clone()));
                    } else if field.required
                        && let Some(first) = options.first()
                    {
                        answers.insert(
                            field.name.clone(),
                            QuestionAnswerValue::Text(first.value.clone()),
                        );
                    }
                }
                QuestionFieldKind::Text { default_value, .. }
                | QuestionFieldKind::Number { default_value, .. }
                | QuestionFieldKind::Integer { default_value, .. } => {
                    answers.insert(
                        field.name.clone(),
                        QuestionAnswerValue::Text(default_value.clone().unwrap_or_default()),
                    );
                }
            }
        }
        Self {
            request_id,
            title,
            message,
            fields,
            active_field_idx: 0,
            answers,
            error: None,
        }
    }

    pub fn validate(&self) -> Result<BTreeMap<String, ElicitationContentValue>, (String, usize)> {
        let mut content = BTreeMap::new();
        for (idx, field) in self.fields.iter().enumerate() {
            let raw = self.answers.get(&field.name);
            match &field.kind {
                QuestionFieldKind::Boolean { .. } => match raw {
                    Some(QuestionAnswerValue::Bool(b)) => {
                        content.insert(field.name.clone(), ElicitationContentValue::Boolean(*b));
                    }
                    _ if field.required => {
                        return Err((format!("\"{}\" requires Yes or No.", field.label), idx));
                    }
                    _ => {}
                },
                QuestionFieldKind::MultiSelect {
                    min_items,
                    max_items,
                    ..
                } => {
                    let selected = match raw {
                        Some(QuestionAnswerValue::Multi(v)) => v.clone(),
                        _ => Vec::new(),
                    };
                    let min = min_items
                        .unwrap_or(0)
                        .max(if field.required { 1 } else { 0 }) as usize;
                    if selected.len() < min {
                        return Err((
                            format!(
                                "\"{}\" requires at least {min} selection(s).",
                                field.label
                            ),
                            idx,
                        ));
                    }
                    if let Some(max) = max_items
                        && selected.len() > *max as usize
                    {
                        return Err((
                            format!("\"{}\" allows at most {max} selection(s).", field.label),
                            idx,
                        ));
                    }
                    if !selected.is_empty() || field.required {
                        content.insert(
                            field.name.clone(),
                            ElicitationContentValue::StringArray(selected),
                        );
                    }
                }
                QuestionFieldKind::SingleSelect { .. } => {
                    let val = match raw {
                        Some(QuestionAnswerValue::Text(s)) => s.trim().to_string(),
                        _ => String::new(),
                    };
                    if val.is_empty() {
                        if field.required {
                            return Err((
                                format!("\"{}\" requires a selection.", field.label),
                                idx,
                            ));
                        }
                    } else {
                        content.insert(field.name.clone(), ElicitationContentValue::String(val));
                    }
                }
                QuestionFieldKind::Text {
                    min_length,
                    max_length,
                    ..
                } => {
                    let val = match raw {
                        Some(QuestionAnswerValue::Text(s)) => s.trim().to_string(),
                        _ => String::new(),
                    };
                    if val.is_empty() {
                        if field.required {
                            return Err((format!("\"{}\" cannot be empty.", field.label), idx));
                        }
                        continue;
                    }
                    if let Some(min) = min_length
                        && (val.chars().count() as u64) < *min
                    {
                        return Err((
                            format!("\"{}\" must be at least {min} characters.", field.label),
                            idx,
                        ));
                    }
                    if let Some(max) = max_length
                        && (val.chars().count() as u64) > *max
                    {
                        return Err((
                            format!("\"{}\" must be at most {max} characters.", field.label),
                            idx,
                        ));
                    }
                    content.insert(field.name.clone(), ElicitationContentValue::String(val));
                }
                QuestionFieldKind::Number {
                    minimum, maximum, ..
                } => {
                    let val = match raw {
                        Some(QuestionAnswerValue::Text(s)) => s.trim().to_string(),
                        _ => String::new(),
                    };
                    if val.is_empty() {
                        if field.required {
                            return Err((format!("\"{}\" cannot be empty.", field.label), idx));
                        }
                        continue;
                    }
                    let num: f64 = val
                        .parse()
                        .ok()
                        .filter(|v: &f64| v.is_finite())
                        .ok_or_else(|| {
                            (format!("\"{}\" must be a valid number.", field.label), idx)
                        })?;
                    if let Some(min) = minimum
                        && num < *min
                    {
                        return Err((format!("\"{}\" must be >= {min}.", field.label), idx));
                    }
                    if let Some(max) = maximum
                        && num > *max
                    {
                        return Err((format!("\"{}\" must be <= {max}.", field.label), idx));
                    }
                    content.insert(field.name.clone(), ElicitationContentValue::Number(num));
                }
                QuestionFieldKind::Integer {
                    minimum, maximum, ..
                } => {
                    let val = match raw {
                        Some(QuestionAnswerValue::Text(s)) => s.trim().to_string(),
                        _ => String::new(),
                    };
                    if val.is_empty() {
                        if field.required {
                            return Err((format!("\"{}\" cannot be empty.", field.label), idx));
                        }
                        continue;
                    }
                    let num: i64 = val.parse().map_err(|_| {
                        (format!("\"{}\" must be a valid integer.", field.label), idx)
                    })?;
                    if let Some(min) = minimum
                        && num < *min
                    {
                        return Err((format!("\"{}\" must be >= {min}.", field.label), idx));
                    }
                    if let Some(max) = maximum
                        && num > *max
                    {
                        return Err((format!("\"{}\" must be <= {max}.", field.label), idx));
                    }
                    content.insert(field.name.clone(), ElicitationContentValue::Integer(num));
                }
            }
        }
        Ok(content)
    }

    pub fn build_accept_response(
        content: BTreeMap<String, ElicitationContentValue>,
    ) -> CreateElicitationResponse {
        CreateElicitationResponse::new(ElicitationAction::Accept(
            ElicitationAcceptAction::new().content(content),
        ))
    }

    pub fn summary_items(&self) -> Vec<(String, String)> {
        self.fields
            .iter()
            .filter_map(|field| {
                let value = match self.answers.get(&field.name)? {
                    QuestionAnswerValue::Bool(b) => if *b { "Yes" } else { "No" }.to_string(),
                    QuestionAnswerValue::Text(s) if !s.trim().is_empty() => s.trim().to_string(),
                    QuestionAnswerValue::Multi(list) if !list.is_empty() => list.join(", "),
                    _ => return None,
                };
                Some((field.label.clone(), value))
            })
            .collect()
    }
}
