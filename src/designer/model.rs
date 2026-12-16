//! Editable configurator model and project file format.
//!
//! The configurator works on a [`ConfigModel`], which wraps the logical
//! [`Configuration`] tree (objects, attributes, tabular sections, forms,
//! modules) and can be loaded from / saved to a standalone project file without
//! losing information. The project format is line-oriented text:
//!
//! ```text
//! CLONE1C-PROJECT 1
//! config.name=...
//! config.synonym=...
//! config.version=...
//! subsystem=...
//! object Catalog Номенклатура
//! synonym=Номенклатура
//! posting=false
//! number_length=9
//! number_auto=true
//! periodic=false
//! module=...
//! attribute Цена Цена Number(15,2) required=false role=Attribute
//! form List ФормаСписка
//! tabular Товары
//! synonym=Товары
//! column Количество Количество Number(15,0) required=true role=Attribute
//! end
//! end
//! ```
//!
//! Special characters in values are escaped: `\\`, `\n`, `\r`, `\t`, `\s`
//! (space) and `\|`. Parse errors carry a 1-based line number; I/O and
//! validation errors use line 0.

use crate::meta::{
    Attribute, AttributeRole, Configuration, FormKind, FormMeta, MetadataObject, ObjectKind,
    TabularSection, TypeDef,
};
use std::collections::HashSet;
use std::fmt;
use std::path::Path;

/// First line of every project file.
pub const PROJECT_FORMAT_HEADER: &str = "CLONE1C-PROJECT 1";

/// Error produced while parsing, validating or storing a project.
///
/// `line` is 1-based for parser errors and 0 for I/O and validation errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectError {
    pub line: usize,
    pub message: String,
}

impl ProjectError {
    pub fn new(line: usize, message: impl Into<String>) -> Self {
        Self {
            line,
            message: message.into(),
        }
    }

    /// Parse error at a 1-based source line.
    pub fn at(line: usize, message: impl Into<String>) -> Self {
        Self::new(line, message)
    }
}

impl fmt::Display for ProjectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line == 0 {
            write!(f, "{}", self.message)
        } else {
            write!(f, "line {}: {}", self.line, self.message)
        }
    }
}

impl std::error::Error for ProjectError {}

/// Editable configuration used by the configurator.
#[derive(Debug, Clone, PartialEq)]
pub struct ConfigModel {
    pub config: Configuration,
}

impl ConfigModel {
    pub fn new(config: Configuration) -> Self {
        Self { config }
    }

    pub fn from_configuration(config: Configuration) -> Self {
        Self::new(config)
    }

    pub fn to_configuration(&self) -> Configuration {
        self.config.clone()
    }

    pub fn object(&self, name: &str) -> Option<&MetadataObject> {
        self.config.object(name)
    }

    pub fn object_mut(&mut self, name: &str) -> Option<&mut MetadataObject> {
        self.config.objects.iter_mut().find(|o| o.name == name)
    }

    /// Adds a new metadata object, rejecting empty and duplicate
    /// (case-insensitive) names.
    pub fn add_object(&mut self, object: MetadataObject) -> Result<(), ProjectError> {
        if object.name.trim().is_empty() {
            return Err(ProjectError::new(
                0,
                "metadata object name must not be empty",
            ));
        }
        let key = object.name.to_lowercase();
        if self
            .config
            .objects
            .iter()
            .any(|o| o.name.to_lowercase() == key)
        {
            return Err(ProjectError::new(
                0,
                format!("duplicate metadata object name `{}`", object.name),
            ));
        }
        self.config.objects.push(object);
        Ok(())
    }

    /// Removes an object by exact name and returns it.
    pub fn remove_object(&mut self, name: &str) -> Option<MetadataObject> {
        let index = self.config.objects.iter().position(|o| o.name == name)?;
        Some(self.config.objects.remove(index))
    }

    /// Checks that all object / attribute / column / tabular section / form
    /// names are non-empty and unique (case-insensitively).
    pub fn validate(&self) -> Result<(), ProjectError> {
        let mut object_names = HashSet::new();
        for object in &self.config.objects {
            if object.name.trim().is_empty() {
                return Err(ProjectError::new(
                    0,
                    "metadata object name must not be empty",
                ));
            }
            if !object_names.insert(object.name.to_lowercase()) {
                return Err(ProjectError::new(
                    0,
                    format!("duplicate metadata object name `{}`", object.name),
                ));
            }

            let mut attribute_names = HashSet::new();
            for attribute in &object.attributes {
                if attribute.name.trim().is_empty() {
                    return Err(ProjectError::new(
                        0,
                        format!("object `{}`: attribute name must not be empty", object.name),
                    ));
                }
                if !attribute_names.insert(attribute.name.to_lowercase()) {
                    return Err(ProjectError::new(
                        0,
                        format!(
                            "object `{}`: duplicate attribute name `{}`",
                            object.name, attribute.name
                        ),
                    ));
                }
            }

            let mut section_names = HashSet::new();
            for section in &object.tabular_sections {
                if section.name.trim().is_empty() {
                    return Err(ProjectError::new(
                        0,
                        format!(
                            "object `{}`: tabular section name must not be empty",
                            object.name
                        ),
                    ));
                }
                if !section_names.insert(section.name.to_lowercase()) {
                    return Err(ProjectError::new(
                        0,
                        format!(
                            "object `{}`: duplicate tabular section name `{}`",
                            object.name, section.name
                        ),
                    ));
                }

                let mut column_names = HashSet::new();
                for column in &section.attributes {
                    if column.name.trim().is_empty() {
                        return Err(ProjectError::new(
                            0,
                            format!(
                                "object `{}`, tabular section `{}`: column name must not be empty",
                                object.name, section.name
                            ),
                        ));
                    }
                    if !column_names.insert(column.name.to_lowercase()) {
                        return Err(ProjectError::new(
                            0,
                            format!(
                                "object `{}`, tabular section `{}`: duplicate column name `{}`",
                                object.name, section.name, column.name
                            ),
                        ));
                    }
                }
            }

            let mut form_names = HashSet::new();
            for form in &object.forms {
                if form.name.trim().is_empty() {
                    return Err(ProjectError::new(
                        0,
                        format!("object `{}`: form name must not be empty", object.name),
                    ));
                }
                if !form_names.insert(form.name.to_lowercase()) {
                    return Err(ProjectError::new(
                        0,
                        format!(
                            "object `{}`: duplicate form name `{}`",
                            object.name, form.name
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    /// Serializes the model into the line-oriented project format.
    pub fn to_project_text(&self) -> String {
        let mut out = String::new();
        out.push_str(PROJECT_FORMAT_HEADER);
        out.push('\n');
        out.push_str(&format!("config.name={}\n", escape(&self.config.name)));
        out.push_str(&format!(
            "config.synonym={}\n",
            escape(&self.config.synonym)
        ));
        out.push_str(&format!(
            "config.version={}\n",
            escape(&self.config.version)
        ));
        for subsystem in &self.config.subsystems {
            out.push_str(&format!("subsystem={}\n", escape(subsystem)));
        }
        for object in &self.config.objects {
            out.push_str(&format!(
                "object {} {}\n",
                object_kind_str(&object.kind),
                escape(&object.name)
            ));
            out.push_str(&format!("synonym={}\n", escape(&object.synonym)));
            out.push_str(&format!("posting={}\n", object.posting));
            out.push_str(&format!("number_length={}\n", object.number_length));
            out.push_str(&format!("number_auto={}\n", object.number_auto));
            out.push_str(&format!("periodic={}\n", object.periodic));
            out.push_str(&format!("module={}\n", escape(&object.module)));
            for attribute in &object.attributes {
                out.push_str(&format_attribute("attribute", attribute));
            }
            for form in &object.forms {
                out.push_str(&format!(
                    "form {} {}\n",
                    form_kind_str(form.kind),
                    escape(&form.name)
                ));
            }
            for section in &object.tabular_sections {
                out.push_str(&format!("tabular {}\n", escape(&section.name)));
                out.push_str(&format!("synonym={}\n", escape(&section.synonym)));
                for column in &section.attributes {
                    out.push_str(&format_attribute("column", column));
                }
                out.push_str("end\n");
            }
            out.push_str("end\n");
        }
        out
    }

    /// Parses a project text and validates the resulting model.
    pub fn from_project_text(text: &str) -> Result<Self, ProjectError> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut config = Configuration {
            name: String::new(),
            synonym: String::new(),
            version: String::new(),
            objects: Vec::new(),
            subsystems: Vec::new(),
        };
        let mut seen_header = false;
        let mut state = State::Top;
        let mut current_object: Option<(MetadataObject, usize)> = None;
        let mut current_tabular: Option<(TabularSection, usize)> = None;

        for (index, raw_line) in text.lines().enumerate() {
            let line_no = index + 1;
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if !seen_header {
                if line != PROJECT_FORMAT_HEADER {
                    return Err(ProjectError::at(
                        line_no,
                        format!("expected project format header `{}`", PROJECT_FORMAT_HEADER),
                    ));
                }
                seen_header = true;
                continue;
            }

            match state {
                State::Top => {
                    if let Some(value) = line.strip_prefix("config.name=") {
                        config.name = unescape(value, line_no)?;
                    } else if let Some(value) = line.strip_prefix("config.synonym=") {
                        config.synonym = unescape(value, line_no)?;
                    } else if let Some(value) = line.strip_prefix("config.version=") {
                        config.version = unescape(value, line_no)?;
                    } else if let Some(value) = line.strip_prefix("subsystem=") {
                        config.subsystems.push(unescape(value, line_no)?);
                    } else {
                        let tokens: Vec<&str> = line.split_whitespace().collect();
                        match tokens[0] {
                            "object" => {
                                if tokens.len() != 3 {
                                    return Err(ProjectError::at(
                                        line_no,
                                        "object: expected `<kind> <name>`",
                                    ));
                                }
                                let kind = parse_object_kind(tokens[1], line_no)?;
                                let name = unescape(tokens[2], line_no)?;
                                current_object = Some((
                                    MetadataObject {
                                        name,
                                        synonym: String::new(),
                                        kind,
                                        attributes: Vec::new(),
                                        tabular_sections: Vec::new(),
                                        forms: Vec::new(),
                                        module: String::new(),
                                        posting: false,
                                        number_length: 0,
                                        number_auto: false,
                                        periodic: false,
                                    },
                                    line_no,
                                ));
                                state = State::Object;
                            }
                            "end" => {
                                return Err(ProjectError::at(
                                    line_no,
                                    "unexpected `end` outside of a block",
                                ));
                            }
                            other => {
                                return Err(ProjectError::at(
                                    line_no,
                                    format!("unknown directive `{}`", other),
                                ));
                            }
                        }
                    }
                }
                State::Object => {
                    if line == "end" || line.starts_with("end ") || line.starts_with("end\t") {
                        if line != "end" {
                            return Err(ProjectError::at(
                                line_no,
                                "unexpected tokens after `end`",
                            ));
                        }
                        let (object, _) = current_object.take().expect("object state");
                        config.objects.push(object);
                        state = State::Top;
                        continue;
                    }
                    let object = &mut current_object.as_mut().expect("object state").0;
                    if let Some(value) = line.strip_prefix("synonym=") {
                        object.synonym = unescape(value, line_no)?;
                    } else if let Some(value) = line.strip_prefix("posting=") {
                        object.posting = parse_bool(value, line_no, "posting")?;
                    } else if let Some(value) = line.strip_prefix("number_length=") {
                        object.number_length = parse_u32(value, line_no, "number_length")?;
                    } else if let Some(value) = line.strip_prefix("number_auto=") {
                        object.number_auto = parse_bool(value, line_no, "number_auto")?;
                    } else if let Some(value) = line.strip_prefix("periodic=") {
                        object.periodic = parse_bool(value, line_no, "periodic")?;
                    } else if let Some(value) = line.strip_prefix("module=") {
                        object.module = unescape(value, line_no)?;
                    } else {
                        let tokens: Vec<&str> = line.split_whitespace().collect();
                        match tokens[0] {
                            "attribute" => {
                                object
                                    .attributes
                                    .push(parse_field(&tokens, line_no, "attribute")?);
                            }
                            "form" => {
                                if tokens.len() != 3 {
                                    return Err(ProjectError::at(
                                        line_no,
                                        "form: expected `<kind> <name>`",
                                    ));
                                }
                                let kind = parse_form_kind(tokens[1], line_no)?;
                                let name = unescape(tokens[2], line_no)?;
                                object.forms.push(FormMeta { name, kind });
                            }
                            "tabular" => {
                                if tokens.len() != 2 {
                                    return Err(ProjectError::at(
                                        line_no,
                                        "tabular: expected `<name>`",
                                    ));
                                }
                                let name = unescape(tokens[1], line_no)?;
                                current_tabular = Some((
                                    TabularSection {
                                        name,
                                        synonym: String::new(),
                                        attributes: Vec::new(),
                                    },
                                    line_no,
                                ));
                                state = State::Tabular;
                            }
                            other => {
                                return Err(ProjectError::at(
                                    line_no,
                                    format!("unknown directive `{}` in object", other),
                                ));
                            }
                        }
                    }
                }
                State::Tabular => {
                    if line == "end" || line.starts_with("end ") || line.starts_with("end\t") {
                        if line != "end" {
                            return Err(ProjectError::at(
                                line_no,
                                "unexpected tokens after `end`",
                            ));
                        }
                        let (tabular, _) = current_tabular.take().expect("tabular state");
                        current_object
                            .as_mut()
                            .expect("object state")
                            .0
                            .tabular_sections
                            .push(tabular);
                        state = State::Object;
                        continue;
                    }
                    let tabular = &mut current_tabular.as_mut().expect("tabular state").0;
                    if let Some(value) = line.strip_prefix("synonym=") {
                        tabular.synonym = unescape(value, line_no)?;
                    } else {
                        let tokens: Vec<&str> = line.split_whitespace().collect();
                        match tokens[0] {
                            "column" => {
                                tabular
                                    .attributes
                                    .push(parse_field(&tokens, line_no, "column")?);
                            }
                            other => {
                                return Err(ProjectError::at(
                                    line_no,
                                    format!("unknown directive `{}` in tabular section", other),
                                ));
                            }
                        }
                    }
                }
            }
        }

        if !seen_header {
            return Err(ProjectError::at(
                1,
                format!("missing project format header `{}`", PROJECT_FORMAT_HEADER),
            ));
        }
        match state {
            State::Top => {}
            State::Object => {
                let (_, open_line) = current_object.expect("object state");
                return Err(ProjectError::at(
                    open_line,
                    "unterminated object block (missing `end`)",
                ));
            }
            State::Tabular => {
                let (_, open_line) = current_tabular.expect("tabular state");
                return Err(ProjectError::at(
                    open_line,
                    "unterminated tabular section block (missing `end`)",
                ));
            }
        }

        let model = ConfigModel::new(config);
        model.validate()?;
        Ok(model)
    }

    /// Validates and saves the model to `path`.
    pub fn save_to_path(&self, path: impl AsRef<Path>) -> Result<(), ProjectError> {
        self.validate()?;
        let path = path.as_ref();
        std::fs::write(path, self.to_project_text())
            .map_err(|e| ProjectError::new(0, format!("failed to write `{}`: {}", path.display(), e)))
    }

    /// Loads and validates a model from `path`.
    pub fn load_from_path(path: impl AsRef<Path>) -> Result<Self, ProjectError> {
        let path = path.as_ref();
        let text = std::fs::read_to_string(path)
            .map_err(|e| ProjectError::new(0, format!("failed to read `{}`: {}", path.display(), e)))?;
        Self::from_project_text(&text)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Top,
    Object,
    Tabular,
}

fn format_attribute(keyword: &str, attribute: &Attribute) -> String {
    format!(
        "{} {} {} {} required={} role={}\n",
        keyword,
        escape(&attribute.name),
        escape(&attribute.synonym),
        type_to_text(&attribute.ty),
        attribute.required,
        role_str(attribute.role)
    )
}

fn type_to_text(ty: &TypeDef) -> String {
    match ty {
        TypeDef::String { length } => format!("String({})", length),
        TypeDef::Number { length, precision } => format!("Number({},{})", length, precision),
        TypeDef::Date => "Date".to_string(),
        TypeDef::Boolean => "Boolean".to_string(),
        TypeDef::Ref { object } => format!("Ref({})", escape(object)),
        TypeDef::Any => "Any".to_string(),
    }
}

fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ' ' => out.push_str("\\s"),
            '|' => out.push_str("\\|"),
            other => out.push(other),
        }
    }
    out
}

fn unescape(value: &str, line_no: usize) -> Result<String, ProjectError> {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('\\') => out.push('\\'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('s') => out.push(' '),
                Some('|') => out.push('|'),
                Some(other) => {
                    return Err(ProjectError::at(
                        line_no,
                        format!("unknown escape sequence `\\{}`", other),
                    ));
                }
                None => {
                    return Err(ProjectError::at(
                        line_no,
                        "dangling escape at end of value",
                    ));
                }
            }
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}

fn parse_bool(value: &str, line_no: usize, field: &str) -> Result<bool, ProjectError> {
    match value.trim() {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(ProjectError::at(
            line_no,
            format!("invalid boolean for {}: `{}`", field, other),
        )),
    }
}

fn parse_u32(value: &str, line_no: usize, field: &str) -> Result<u32, ProjectError> {
    let value = value.trim();
    value.parse::<u32>().map_err(|_| {
        ProjectError::at(
            line_no,
            format!("invalid integer for {}: `{}`", field, value),
        )
    })
}

fn parse_type(token: &str, line_no: usize) -> Result<TypeDef, ProjectError> {
    match token {
        "Date" => return Ok(TypeDef::Date),
        "Boolean" => return Ok(TypeDef::Boolean),
        "Any" => return Ok(TypeDef::Any),
        _ => {}
    }
    if let Some(inner) = token
        .strip_prefix("String(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        let length = parse_u32(inner, line_no, "String length")?;
        return Ok(TypeDef::String { length });
    }
    if let Some(inner) = token
        .strip_prefix("Number(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        let mut parts = inner.split(',');
        let length_part = parts.next().unwrap_or("");
        let precision_part = parts.next();
        let extra = parts.next();
        if precision_part.is_none() || extra.is_some() {
            return Err(ProjectError::at(
                line_no,
                format!(
                    "invalid Number type `{}`: expected `Number(length,precision)`",
                    token
                ),
            ));
        }
        let length = parse_u32(length_part, line_no, "Number length")?;
        let precision = parse_u32(precision_part.unwrap(), line_no, "Number precision")?;
        return Ok(TypeDef::Number { length, precision });
    }
    if let Some(inner) = token
        .strip_prefix("Ref(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        let object = unescape(inner, line_no)?;
        return Ok(TypeDef::Ref { object });
    }
    Err(ProjectError::at(
        line_no,
        format!("unknown type `{}`", token),
    ))
}

fn parse_field(
    tokens: &[&str],
    line_no: usize,
    keyword: &str,
) -> Result<Attribute, ProjectError> {
    if tokens.len() != 6 {
        return Err(ProjectError::at(
            line_no,
            format!(
                "{}: expected `<name> <synonym> <type> required=<bool> role=<role>`",
                keyword
            ),
        ));
    }
    let name = unescape(tokens[1], line_no)?;
    let synonym = unescape(tokens[2], line_no)?;
    let ty = parse_type(tokens[3], line_no)?;
    let required_value = tokens[4].strip_prefix("required=").ok_or_else(|| {
        ProjectError::at(
            line_no,
            format!(
                "{}: expected `required=<bool>`, got `{}`",
                keyword, tokens[4]
            ),
        )
    })?;
    let required = parse_bool(required_value, line_no, "required")?;
    let role_value = tokens[5].strip_prefix("role=").ok_or_else(|| {
        ProjectError::at(
            line_no,
            format!("{}: expected `role=<role>`, got `{}`", keyword, tokens[5]),
        )
    })?;
    let role = parse_role(role_value, line_no)?;
    Ok(Attribute {
        name,
        synonym,
        ty,
        required,
        role,
    })
}

fn parse_object_kind(token: &str, line_no: usize) -> Result<ObjectKind, ProjectError> {
    match token {
        "Catalog" => Ok(ObjectKind::Catalog),
        "Document" => Ok(ObjectKind::Document),
        "Enumeration" => Ok(ObjectKind::Enumeration),
        "AccumulationRegister" => Ok(ObjectKind::AccumulationRegister),
        "InformationRegister" => Ok(ObjectKind::InformationRegister),
        "Report" => Ok(ObjectKind::Report),
        "DataProcessor" => Ok(ObjectKind::DataProcessor),
        "Constant" => Ok(ObjectKind::Constant),
        other => Err(ProjectError::at(
            line_no,
            format!("unknown object kind `{}`", other),
        )),
    }
}

fn object_kind_str(kind: &ObjectKind) -> &'static str {
    match kind {
        ObjectKind::Catalog => "Catalog",
        ObjectKind::Document => "Document",
        ObjectKind::Enumeration => "Enumeration",
        ObjectKind::AccumulationRegister => "AccumulationRegister",
        ObjectKind::InformationRegister => "InformationRegister",
        ObjectKind::Report => "Report",
        ObjectKind::DataProcessor => "DataProcessor",
        ObjectKind::Constant => "Constant",
    }
}

fn parse_form_kind(token: &str, line_no: usize) -> Result<FormKind, ProjectError> {
    match token {
        "List" => Ok(FormKind::List),
        "Item" => Ok(FormKind::Item),
        "Choice" => Ok(FormKind::Choice),
        other => Err(ProjectError::at(
            line_no,
            format!("unknown form kind `{}`", other),
        )),
    }
}

fn form_kind_str(kind: FormKind) -> &'static str {
    match kind {
        FormKind::List => "List",
        FormKind::Item => "Item",
        FormKind::Choice => "Choice",
    }
}

fn parse_role(token: &str, line_no: usize) -> Result<AttributeRole, ProjectError> {
    match token {
        "Attribute" => Ok(AttributeRole::Attribute),
        "Dimension" => Ok(AttributeRole::Dimension),
        "Resource" => Ok(AttributeRole::Resource),
        other => Err(ProjectError::at(
            line_no,
            format!("unknown attribute role `{}`", other),
        )),
    }
}

fn role_str(role: AttributeRole) -> &'static str {
    match role {
        AttributeRole::Attribute => "Attribute",
        AttributeRole::Dimension => "Dimension",
        AttributeRole::Resource => "Resource",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::demo::demo_configuration;

    fn empty_object(name: &str) -> MetadataObject {
        MetadataObject {
            name: name.into(),
            synonym: name.into(),
            kind: ObjectKind::Catalog,
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
            forms: Vec::new(),
            module: String::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        }
    }

    fn any_attr(name: &str) -> Attribute {
        Attribute {
            name: name.into(),
            synonym: name.into(),
            ty: TypeDef::Any,
            required: false,
            role: AttributeRole::Attribute,
        }
    }

    fn parse_err(text: &str) -> ProjectError {
        ConfigModel::from_project_text(text).expect_err("expected a project parse error")
    }

    #[test]
    fn demo_configuration_round_trip() {
        let config = demo_configuration();
        let model = ConfigModel::from_configuration(config.clone());
        let text = model.to_project_text();
        assert!(text.starts_with("CLONE1C-PROJECT 1\n"));
        let parsed = ConfigModel::from_project_text(&text).expect("parse demo project");
        assert_eq!(parsed, model);
        assert_eq!(parsed.to_configuration(), config);
        assert_eq!(parsed.to_project_text(), text);
    }

    #[test]
    fn round_trip_all_kinds_types_roles_and_special_chars() {
        let module =
            "Процедура Тест(Отказ)\n\tСообщить(\"a\\b | c = d\");\r\n\t// таб\tтут\nКонецПроцедуры";
        let all_kinds = [
            ObjectKind::Catalog,
            ObjectKind::Document,
            ObjectKind::Enumeration,
            ObjectKind::AccumulationRegister,
            ObjectKind::InformationRegister,
            ObjectKind::Report,
            ObjectKind::DataProcessor,
            ObjectKind::Constant,
        ];
        let mut objects = Vec::new();
        for (i, kind) in all_kinds.iter().enumerate() {
            let mut object = empty_object(&format!("Объект {} | {}", i, object_kind_str(kind)));
            object.kind = kind.clone();
            object.synonym = "Синоним с пробелами | и \\ слэшем".into();
            objects.push(object);
        }

        let rich = &mut objects[0];
        rich.name = "Справочник с пробелами".into();
        rich.attributes = vec![
            Attribute {
                name: "Строка".into(),
                synonym: "Строка | слэш \\ и =\nперенос".into(),
                ty: TypeDef::String { length: 150 },
                required: true,
                role: AttributeRole::Attribute,
            },
            Attribute {
                name: "Число".into(),
                synonym: "Число".into(),
                ty: TypeDef::Number {
                    length: 15,
                    precision: 2,
                },
                required: false,
                role: AttributeRole::Dimension,
            },
            Attribute {
                name: "Дата".into(),
                synonym: "Дата".into(),
                ty: TypeDef::Date,
                required: false,
                role: AttributeRole::Resource,
            },
            Attribute {
                name: "Флаг".into(),
                synonym: "Флаг".into(),
                ty: TypeDef::Boolean,
                required: true,
                role: AttributeRole::Attribute,
            },
            Attribute {
                name: "Ссылка".into(),
                synonym: "Ссылка".into(),
                ty: TypeDef::Ref {
                    object: "Объект (с) | пробелами\\и=знаком".into(),
                },
                required: false,
                role: AttributeRole::Attribute,
            },
            Attribute {
                name: "Любой".into(),
                synonym: "Любой".into(),
                ty: TypeDef::Any,
                required: false,
                role: AttributeRole::Attribute,
            },
        ];
        rich.forms = vec![
            FormMeta {
                name: "Форма списка | 1".into(),
                kind: FormKind::List,
            },
            FormMeta {
                name: "Форма элемента".into(),
                kind: FormKind::Item,
            },
            FormMeta {
                name: "Форма выбора\\2".into(),
                kind: FormKind::Choice,
            },
        ];
        rich.tabular_sections = vec![
            TabularSection {
                name: "Секция с пробелом".into(),
                synonym: "Табличная часть | \\ =".into(),
                attributes: vec![
                    Attribute {
                        name: "Колонка".into(),
                        synonym: "Колонка".into(),
                        ty: TypeDef::String { length: 20 },
                        required: true,
                        role: AttributeRole::Attribute,
                    },
                    Attribute {
                        name: "Сумма".into(),
                        synonym: "Сумма".into(),
                        ty: TypeDef::Number {
                            length: 10,
                            precision: 2,
                        },
                        required: false,
                        role: AttributeRole::Attribute,
                    },
                ],
            },
            TabularSection {
                name: "ПустаяСекция".into(),
                synonym: "Пустая".into(),
                attributes: Vec::new(),
            },
        ];
        rich.module = module.into();
        rich.posting = true;
        rich.number_length = 12;
        rich.number_auto = true;
        rich.periodic = true;

        let config = Configuration {
            name: "Конфигурация | тест".into(),
            synonym: "Синоним\nконфигурации".into(),
            version: "1.2.3".into(),
            objects,
            subsystems: vec!["Раздел 1".into(), "Раздел | 2 \\".into()],
        };
        let model = ConfigModel::new(config.clone());
        assert!(model.validate().is_ok());

        let text = model.to_project_text();
        let parsed = ConfigModel::from_project_text(&text).expect("parse rich project");
        assert_eq!(parsed, model);
        assert_eq!(parsed.to_configuration(), config);
        let parsed_object = parsed.object("Справочник с пробелами").unwrap();
        assert_eq!(parsed_object.module, module);
        assert_eq!(
            parsed_object.attributes[0].synonym,
            "Строка | слэш \\ и =\nперенос"
        );
        assert_eq!(
            parsed_object.attributes[4].ty,
            TypeDef::Ref {
                object: "Объект (с) | пробелами\\и=знаком".into()
            }
        );
        assert_eq!(parsed_object.tabular_sections[0].name, "Секция с пробелом");
        assert_eq!(parsed.to_project_text(), text);
    }

    #[test]
    fn project_file_save_and_load_round_trip() {
        let model = ConfigModel::new(demo_configuration());
        let path = std::env::temp_dir().join(format!(
            "clone1c_project_test_{}.1cproj",
            std::process::id()
        ));
        model.save_to_path(&path).expect("save project");
        let loaded = ConfigModel::load_from_path(&path).expect("load project");
        assert_eq!(loaded, model);
        std::fs::remove_file(&path).ok();

        let missing = std::env::temp_dir().join(format!(
            "clone1c_project_missing_{}.1cproj",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&missing);
        let err = ConfigModel::load_from_path(&missing).unwrap_err();
        assert_eq!(err.line, 0);
        assert!(err.message.contains("failed to read"), "{}", err.message);
        assert!(!err.to_string().starts_with("line "));

        let invalid = ConfigModel::new(Configuration {
            name: "x".into(),
            synonym: String::new(),
            version: "1".into(),
            objects: vec![empty_object("")],
            subsystems: Vec::new(),
        });
        let invalid_path = std::env::temp_dir().join(format!(
            "clone1c_project_invalid_{}.1cproj",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&invalid_path);
        let err = invalid.save_to_path(&invalid_path).unwrap_err();
        assert_eq!(err.line, 0);
        assert!(err.message.contains("empty"), "{}", err.message);
        assert!(!invalid_path.exists());
        let _ = std::fs::remove_file(&invalid_path);
    }

    #[test]
    fn parser_errors_have_line_numbers() {
        let err = parse_err("not a project\n");
        assert_eq!(err.line, 1);
        assert!(err.message.contains("header"), "{}", err.message);
        assert!(err.to_string().starts_with("line 1:"));

        let err = parse_err("CLONE1C-PROJECT 1\nobject Catalog A\nsynonym=A\n");
        assert_eq!(err.line, 2);
        assert!(err.message.contains("unterminated object"), "{}", err.message);

        let err = parse_err("CLONE1C-PROJECT 1\nobject Catalog A\ntabular T\nsynonym=T\n");
        assert_eq!(err.line, 3);
        assert!(
            err.message.contains("unterminated tabular"),
            "{}",
            err.message
        );

        let err = parse_err("CLONE1C-PROJECT 1\nconfig.name=X\n\n# comment\nmystery value\n");
        assert_eq!(err.line, 5);
        assert_eq!(err.to_string(), "line 5: unknown directive `mystery`");

        let err = parse_err("CLONE1C-PROJECT 1\n\nobject Widget X\n");
        assert_eq!(err.line, 3);
        assert!(err.message.contains("unknown object kind"), "{}", err.message);

        let err = parse_err(
            "CLONE1C-PROJECT 1\nobject Catalog A\nattribute Поле Поле Money required=false role=Attribute\n",
        );
        assert_eq!(err.line, 3);
        assert!(err.message.contains("unknown type"), "{}", err.message);

        let err = parse_err("CLONE1C-PROJECT 1\nobject Catalog A\nposting=yes\n");
        assert_eq!(err.line, 3);
        assert!(err.message.contains("invalid boolean"), "{}", err.message);

        let err = parse_err("CLONE1C-PROJECT 1\nobject Catalog A\nnumber_length=abc\n");
        assert_eq!(err.line, 3);
        assert!(err.message.contains("invalid integer"), "{}", err.message);

        let err = parse_err("CLONE1C-PROJECT 1\nobject Catalog A\nsynonym=bad\\q\n");
        assert_eq!(err.line, 3);
        assert!(err.message.contains("escape"), "{}", err.message);

        let err = parse_err(
            "CLONE1C-PROJECT 1\nobject Catalog A\nattribute Поле Поле String(10) required=false role=Secret\n",
        );
        assert_eq!(err.line, 3);
        assert!(
            err.message.contains("unknown attribute role"),
            "{}",
            err.message
        );

        let err = parse_err("CLONE1C-PROJECT 1\nobject Catalog A\nform Grid Ф\n");
        assert_eq!(err.line, 3);
        assert!(err.message.contains("unknown form kind"), "{}", err.message);

        let err = parse_err("CLONE1C-PROJECT 1\nend\n");
        assert_eq!(err.line, 2);
        assert!(err.message.contains("unexpected `end`"), "{}", err.message);

        let err = parse_err(
            "CLONE1C-PROJECT 1\nobject Catalog A\nattribute Поле Поле String(10) optional=true role=Attribute\n",
        );
        assert_eq!(err.line, 3);
        assert!(
            err.message.contains("expected `required=<bool>`"),
            "{}",
            err.message
        );

        let err = parse_err(
            "CLONE1C-PROJECT 1\nobject Catalog A\nend\nobject Catalog a\nend\n",
        );
        assert_eq!(err.line, 0);
        assert!(
            err.message.contains("duplicate metadata object"),
            "{}",
            err.message
        );
    }

    #[test]
    fn validate_and_edit_model() {
        let mut model = ConfigModel::new(demo_configuration());
        assert!(model.validate().is_ok());

        {
            let orders = model.object_mut("Заказы").expect("orders object");
            orders.synonym = "Заказы покупателей".into();
            orders.attributes.push(any_attr("Сумма"));
        }
        assert_eq!(model.object("Заказы").unwrap().attributes.len(), 2);

        let new_object = empty_object("Валюты");
        model.add_object(new_object.clone()).expect("add object");
        assert!(model.object("Валюты").is_some());

        let mut duplicate = new_object.clone();
        duplicate.name = "валюты".into();
        let err = model.add_object(duplicate.clone()).unwrap_err();
        assert_eq!(err.line, 0);
        assert!(err.message.contains("duplicate"), "{}", err.message);

        let empty = empty_object("");
        let err = model.add_object(empty).unwrap_err();
        assert_eq!(err.line, 0);
        assert!(err.message.contains("empty"), "{}", err.message);

        let removed = model.remove_object("Валюты");
        assert_eq!(removed.map(|o| o.name), Some("Валюты".into()));
        assert!(model.object("Валюты").is_none());
        assert!(model.remove_object("НетТакого").is_none());
        assert!(model.validate().is_ok());

        let mut bad = model.clone();
        bad.config.objects.push(empty_object("номенклатура"));
        let err = bad.validate().unwrap_err();
        assert_eq!(err.line, 0);
        assert!(
            err.message.contains("duplicate metadata object"),
            "{}",
            err.message
        );

        let mut bad = model.clone();
        bad.object_mut("Номенклатура")
            .unwrap()
            .attributes
            .push(any_attr("цена"));
        let err = bad.validate().unwrap_err();
        assert_eq!(err.line, 0);
        assert!(
            err.message.contains("duplicate attribute"),
            "{}",
            err.message
        );
        assert!(err.message.contains("Номенклатура"), "{}", err.message);

        let mut bad = model.clone();
        bad.object_mut("Номенклатура")
            .unwrap()
            .attributes
            .push(Attribute {
                name: "   ".into(),
                synonym: String::new(),
                ty: TypeDef::Any,
                required: false,
                role: AttributeRole::Attribute,
            });
        let err = bad.validate().unwrap_err();
        assert_eq!(err.line, 0);
        assert!(err.message.contains("empty"), "{}", err.message);

        let mut bad = model.clone();
        bad.object_mut("Заказы").unwrap().tabular_sections[0]
            .attributes
            .push(any_attr("сумма"));
        let err = bad.validate().unwrap_err();
        assert_eq!(err.line, 0);
        assert!(err.message.contains("duplicate column"), "{}", err.message);

        let mut bad = model.clone();
        let section = bad.object_mut("Заказы").unwrap().tabular_sections[0].clone();
        bad.object_mut("Заказы")
            .unwrap()
            .tabular_sections
            .push(section);
        let err = bad.validate().unwrap_err();
        assert_eq!(err.line, 0);
        assert!(
            err.message.contains("duplicate tabular section"),
            "{}",
            err.message
        );

        let mut bad = model.clone();
        bad.object_mut("Номенклатура")
            .unwrap()
            .forms
            .push(FormMeta {
                name: "формасписка".into(),
                kind: FormKind::Item,
            });
        let err = bad.validate().unwrap_err();
        assert_eq!(err.line, 0);
        assert!(err.message.contains("duplicate form"), "{}", err.message);
    }

    #[test]
    fn edited_model_exports_and_round_trips() {
        let mut model = ConfigModel::new(demo_configuration());
        model.config.name = "Моя конфигурация".into();
        model.config.version = "2.0".into();
        model.config.subsystems.push("Сервис".into());
        {
            let catalog = model.object_mut("Номенклатура").unwrap();
            catalog.synonym = "Товары и услуги".into();
            catalog.module =
                "Процедура ПриЗаписи(Отказ)\n\tЕсли Цена < 0 Тогда\n\t\tОтказ = Истина;\n\tКонецЕсли;\nКонецПроцедуры"
                    .into();
            catalog.attributes.push(Attribute {
                name: "Артикул".into(),
                synonym: "Артикул | код".into(),
                ty: TypeDef::String { length: 30 },
                required: true,
                role: AttributeRole::Attribute,
            });
            catalog.forms.push(FormMeta {
                name: "ФормаВыбора".into(),
                kind: FormKind::Choice,
            });
        }
        {
            let orders = model.object_mut("Заказы").unwrap();
            orders.tabular_sections.push(TabularSection {
                name: "Услуги".into(),
                synonym: "Услуги".into(),
                attributes: vec![Attribute {
                    name: "Наименование".into(),
                    synonym: "Наименование".into(),
                    ty: TypeDef::String { length: 100 },
                    required: true,
                    role: AttributeRole::Attribute,
                }],
            });
        }
        model.validate().expect("valid edited model");

        let exported = model.to_configuration();
        assert_eq!(exported.name, "Моя конфигурация");
        assert_eq!(exported.version, "2.0");
        assert!(exported
            .object("Номенклатура")
            .unwrap()
            .attributes
            .iter()
            .any(|a| a.name == "Артикул"));
        assert!(exported
            .object("Заказы")
            .unwrap()
            .tabular_section("Услуги")
            .is_some());
        assert!(exported.subsystems.iter().any(|s| s == "Сервис"));

        let text = model.to_project_text();
        let reparsed = ConfigModel::from_project_text(&text).expect("reparse edited project");
        assert_eq!(reparsed, model);
        assert_eq!(reparsed.to_configuration(), exported);
        assert_eq!(
            reparsed.object("Номенклатура").unwrap().module,
            model.object("Номенклатура").unwrap().module
        );
    }
}
