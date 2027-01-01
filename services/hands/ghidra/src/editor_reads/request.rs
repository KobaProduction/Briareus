use super::*;
use serde::Deserialize;

const INVALID: StatusCode = StatusCode::BAD_REQUEST;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Read {
    pub operation: String,
    pub arguments: Arguments,
    pub session_generation: Option<String>,
    file_id: Option<String>,
}

pub(super) struct Selector {
    pub project: String,
    pub program: String,
    pub page: Option<Page>,
}

pub(super) struct Page {
    pub offset: usize,
    pub limit: usize,
    pub filter: String,
}

fn text(input: &str) -> bool {
    !input.trim().is_empty() && input.len() <= 512 && !input.chars().any(char::is_control)
}
fn number(args: &Arguments, name: &str, default: u64, max: u64) -> Reply<usize> {
    let value = match args.get(name) {
        Some(v) => v.as_u64().ok_or(INVALID)?,
        None => default,
    };
    (value <= max).then_some(value as usize).ok_or(INVALID)
}

impl Page {
    fn parse(args: &Arguments) -> Reply<Self> {
        let offset = number(args, "offset", 0, i32::MAX as u64 - 101)?;
        let limit = number(args, "limit", 100, 101)?;
        if limit == 0 {
            return Err(INVALID);
        }
        let filter = Self::filter(args)?;
        Ok(Self {
            offset,
            limit,
            filter,
        })
    }
    fn filter(args: &Arguments) -> Reply<String> {
        Ok(match args.get("filter") {
            None => String::new(),
            Some(v) => v
                .as_str()
                .filter(|s| text(s))
                .ok_or(INVALID)?
                .trim()
                .to_lowercase(),
        })
    }
}

impl Read {
    fn string(&self, name: &str) -> Reply<&str> {
        self.arguments
            .get(name)
            .and_then(Value::as_str)
            .filter(|s| text(s))
            .ok_or(INVALID)
    }

    fn fields(&self, allowed: &[&str]) -> Reply<()> {
        self.arguments
            .keys()
            .all(|k| {
                matches!(k.as_str(), "project_id" | "program") || allowed.contains(&k.as_str())
            })
            .then_some(())
            .ok_or(INVALID)
    }

    fn operation(&self) -> Reply<Option<Page>> {
        match self.operation.as_str() {
            "list_functions_enhanced" => {
                self.fields(&["offset", "limit", "filter"])?;
                return Page::parse(&self.arguments).map(Some);
            }
            "list_segments" | "list_imports" | "list_exports" | "list_globals" => {
                self.list_page()?
            }
            "get_current_program_info" | "list_bookmarks" => self.fields(&[])?,
            _ => self.by_address()?,
        }
        Ok(None)
    }

    fn list_page(&self) -> Reply<()> {
        self.fields(&["offset", "limit"])?;
        number(&self.arguments, "offset", 0, 100_000)?;
        self.limit(100)
    }
    fn limit(&self, max: u64) -> Reply<()> {
        (number(&self.arguments, "limit", max, max)? > 0)
            .then_some(())
            .ok_or(INVALID)
    }
    fn by_address(&self) -> Reply<()> {
        self.string("address")?;
        match self.operation.as_str() {
            "get_function_by_address" | "get_comment" | crate::confidence::READ_ROUTE => {
                self.fields(&["address"])
            }
            "get_function_variables" => {
                self.fields(&["address", "limit"])?;
                self.limit(200)
            }
            "decompile_function" => self.decompile_options(),
            _ => Err(INVALID),
        }
    }

    fn decompile_options(&self) -> Reply<()> {
        self.fields(&["address", "structured"])?;
        if self
            .arguments
            .get("structured")
            .is_some_and(|s| !s.is_boolean())
        {
            return Err(INVALID);
        }
        Ok(())
    }

    pub fn validate(&self) -> Reply<Selector> {
        let project = self.string("project_id")?.to_owned();
        let program = self.string("program")?.to_owned();
        if !crate::bulk::path_ok(&program)
            || self.file_id.as_deref().is_some_and(|id| !text(id))
            || self
                .session_generation
                .as_deref()
                .is_some_and(|id| !text(id))
        {
            return Err(INVALID);
        }
        Ok(Selector {
            project,
            program,
            page: self.operation()?,
        })
    }

    fn pinned(&self) -> bool {
        matches!(
            self.operation.as_str(),
            "get_function_by_address" | "get_comment"
        ) || (self.operation == "decompile_function"
            && self.arguments.get("structured") == Some(&Value::Bool(true)))
    }
    pub fn check_source(&self, value: &Value, key: &Key) -> Reply<()> {
        if self.pinned()
            && (value["program"] != key.program || !value["file_id"].as_str().is_some_and(text))
        {
            return Err(BAD_DATA);
        }
        if self.operation == crate::confidence::READ_ROUTE
            && (!value["file_id"].as_str().is_some_and(text)
                || value["session_generation"] != key.generation)
        {
            return Err(BAD_DATA);
        }
        if self.operation == "get_current_program_info" && value["path"] != key.program {
            return Err(BAD_DATA);
        }
        Ok(())
    }

    pub fn check_identity(&self, value: &Value, key: &Key) -> Reply<()> {
        if value
            .get("session_generation")
            .is_some_and(|s| s != &key.generation)
        {
            return Err(STALE);
        }
        let file = value.get("file_id").or_else(|| value.get("domain_file_id"));
        if self
            .file_id
            .as_deref()
            .is_some_and(|s| file.and_then(Value::as_str) != Some(s))
        {
            return Err(STALE);
        }
        Ok(())
    }
}
