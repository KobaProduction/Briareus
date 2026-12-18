//! Agent-facing function evidence markup carried inside native Ghidra project
//! symbols/comments. No Analyzer-G, Panel or external confidence database.
//! Native apply_function_documentation owns the write transaction; returned
//! success is independently checked against saved readback, not trusted alone.
use rmcp::{ErrorData, model::Tool};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::vocabulary::VocabularyMode;

pub const READ_ROUTE: &str = "internal_read_function_evidence";
pub const WRITE_ROUTE: &str = "internal_write_function_evidence";
const MARKER: &str = "BRIAREUS_EVIDENCE_V1:";
const MAX_DESCRIPTION: usize = 4096;
const MAX_EVIDENCE: usize = 1024;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    Hypothesis,
    StrongHypothesis,
    Proven,
}

impl Confidence {
    fn suffix(self) -> &'static str {
        match self {
            Self::Hypothesis => "__GUESS",
            Self::StrongHypothesis => "__LIKELY",
            Self::Proven => "__TRACED",
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub kind: EvidenceKind,
    pub reference: String,
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    Manual,
    Static,
    RuntimeTrace,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Markup {
    version: u8,
    pub name: String,
    pub description: String,
    pub confidence: Confidence,
    pub evidence: Evidence,
    original_comment: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WriteInput {
    pub project_id: String,
    pub program: String,
    pub address: String,
    pub expected_native_name: String,
    pub name: String,
    pub description: String,
    pub confidence: Confidence,
    pub evidence: Evidence,
    #[serde(default)]
    pub replace_existing_comment: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadInput {
    pub project_id: String,
    pub program: String,
    pub address: String,
}

pub fn read_name(mode: VocabularyMode) -> &'static str {
    match mode {
        VocabularyMode::Command => "read_action_evidence",
        VocabularyMode::Standard => "read_function_evidence",
    }
}

pub fn write_name(mode: VocabularyMode) -> &'static str {
    match mode {
        VocabularyMode::Command => "annotate_action",
        VocabularyMode::Standard => "annotate_function",
    }
}

pub fn read_tool(mode: VocabularyMode) -> Tool {
    Tool::new(
        read_name(mode),
        "Read native function name, description and confidence suffix, with explicit unclassified/invalid evidence.",
        json!({"type":"object","additionalProperties":false,
            "required":["project_id","program","address"],
            "properties":{"project_id":{"type":"string"},"program":{"type":"string"},
                "address":{"type":"string"}}})
        .as_object()
        .unwrap()
        .clone(),
    )
}

pub fn write_tool(mode: VocabularyMode) -> Tool {
    Tool::new(write_name(mode),"Set a function's name, description and evidence level inside the Ghidra project. Proven requires native verified runtime tracing, currently unsupported. Native write has readback; never blindly retry.",
        json!({"type":"object","additionalProperties":false,
            "required":["project_id","program","address","expected_native_name",
                "name","description","confidence","evidence"],
            "properties":{
                "project_id":{"type":"string"},"program":{"type":"string"},
                "address":{"type":"string"},"expected_native_name":{"type":"string"},
                "name":{"type":"string","description":"Semantic snake_case name without a confidence suffix"},
                "description":{"type":"string","description":"Function behavior description, retained verbatim in native function comment"},
                "confidence":{"type":"string","enum":["hypothesis","strong_hypothesis","proven"]},
                "evidence":{"type":"object","additionalProperties":false,
                    "required":["kind","reference"],"properties":{
                        "kind":{"type":"string","enum":["manual","static","runtime_trace"]},
                        "reference":{"type":"string"}}},
                "replace_existing_comment":{"type":"boolean","default":false}
            }}).as_object().unwrap().clone())
}

fn reject(reason: &str) -> ErrorData {
    ErrorData::invalid_params(reason.to_owned(), None)
}

fn target_ok(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= 512
}

fn native_selector(input: &ReadInput) -> Result<Map<String, Value>, ErrorData> {
    if !target_ok(&input.project_id) || !target_ok(&input.program) || !target_ok(&input.address) {
        return Err(reject("Explicit project/program/address required"));
    }
    Ok(Map::from_iter([
        ("project_id".into(), json!(input.project_id)),
        ("program".into(), json!(input.program)),
        ("address".into(), json!(input.address)),
    ]))
}

pub fn parse_read(args: Map<String, Value>) -> Result<ReadInput, ErrorData> {
    let input: ReadInput = serde_json::from_value(Value::Object(args))
        .map_err(|_| reject("Invalid evidence read input"))?;
    native_selector(&input)?;
    Ok(input)
}

pub fn parse_write(args: Map<String, Value>) -> Result<WriteInput, ErrorData> {
    let input: WriteInput = serde_json::from_value(Value::Object(args))
        .map_err(|_| reject("Invalid evidence annotation input"))?;
    native_selector(&ReadInput {
        project_id: input.project_id.clone(),
        program: input.program.clone(),
        address: input.address.clone(),
    })?;
    validate_write(&input)?;
    Ok(input)
}

fn good_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        && (3..=105).contains(&name.len())
        && !has_confidence_suffix(name)
}

fn has_confidence_suffix(name: &str) -> bool {
    name.ends_with(Confidence::Hypothesis.suffix())
        || name.ends_with(Confidence::StrongHypothesis.suffix())
        || name.ends_with(Confidence::Proven.suffix())
}

fn validate_write(input: &WriteInput) -> Result<(), ErrorData> {
    if !good_name(&input.name)
        || !target_ok(&input.expected_native_name)
        || input.description.trim().is_empty()
        || input.description.len() > MAX_DESCRIPTION
        || !target_ok(&input.evidence.reference)
        || input.evidence.reference.len() > MAX_EVIDENCE
    {
        return Err(reject(
            "Invalid name, description, expected native identity or evidence",
        ));
    }
    if input.confidence == Confidence::Proven || input.evidence.kind == EvidenceKind::RuntimeTrace {
        return Err(reject(
            "unsupported: proven/runtime_trace requires verified native execution trace",
        ));
    }
    Ok(())
}

pub fn read_selector(input: &ReadInput) -> Result<Map<String, Value>, ErrorData> {
    native_selector(input)
}

fn nibble(byte: u8) -> u8 {
    if byte < 10 {
        b'0' + byte
    } else {
        b'a' + byte - 10
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(char::from(nibble(byte >> 4)));
        out.push(char::from(nibble(byte & 15)));
    }
    out
}

fn unhex(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(bytes.len() / 2);
    if !bytes.len().is_multiple_of(2) || bytes.len() > 24_576 {
        return None;
    }
    for pair in bytes.chunks_exact(2) {
        let hi = char::from(pair[0]).to_digit(16)? as u8;
        let lo = char::from(pair[1]).to_digit(16)? as u8;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn decoded_comment(raw: &str) -> Option<Markup> {
    let bytes = raw.strip_prefix(MARKER)?;
    let decoded = unhex(bytes.as_bytes())?;
    let value: Markup = serde_json::from_slice(&decoded).ok()?;
    (value.version == 1).then_some(value)
}

fn valid_raw_name(name: &str, markup: &Markup) -> bool {
    good_name(&markup.name) && name == format!("{}{}", markup.name, markup.confidence.suffix())
}

fn read_fields(result: &Value) -> Result<(&str, Option<&str>), ErrorData> {
    let name = result
        .get("function_name")
        .and_then(Value::as_str)
        .ok_or_else(|| reject("Native function name unavailable"))?;
    let comment = result.get("plate_comment").and_then(Value::as_str);
    Ok((name, comment))
}

pub fn interpret(read: &Value) -> Result<Value, ErrorData> {
    let (name, comment) = read_fields(read)?;
    let markup = comment
        .and_then(decoded_comment)
        .filter(|data| valid_raw_name(name, data));
    if let Some(data) = markup {
        return Ok(managed_comment_view(name, data));
    }
    Ok(json!({"raw_name":name,"name":name,"description":comment,
        "confidence":"unclassified","evidence":null,"managed":false,
        "verified_runtime_trace":false,
        "invalid_managed_suffix":has_confidence_suffix(name)}))
}

fn managed_comment_view(name: &str, data: Markup) -> Value {
    if data.confidence == Confidence::Proven || data.evidence.kind == EvidenceKind::RuntimeTrace
    {
        return json!({"raw_name":name,"name":data.name,
            "description":data.description,"confidence":"unclassified",
            "claimed_confidence":data.confidence,
            "evidence":data.evidence,"managed":false,"verified_runtime_trace":false,
            "warning":"Native execution trace not independently verified"});
    }
    json!({"raw_name":name,"name":data.name,"description":data.description,
        "confidence":data.confidence,"evidence":data.evidence,
        "original_comment":data.original_comment,"managed":true,
        "verified_runtime_trace":false})
}

pub fn planned_write(
    input: &WriteInput,
    previous: &Value,
) -> Result<Map<String, Value>, ErrorData> {
    let original_comment = original_note(input, previous)?;
    let markup = Markup {
        version: 1,
        name: input.name.clone(),
        description: input.description.clone(),
        confidence: input.confidence,
        evidence: input.evidence.clone(),
        original_comment,
    };
    annotation_payload(input, &markup)
}

fn matching_previous_comment<'a>(
    input: &WriteInput,
    previous: &'a Value,
) -> Result<(&'a str, Option<&'a str>), ErrorData> {
    let (previous_name, previous_comment) = read_fields(previous)?;
    if previous_name != input.expected_native_name {
        return Err(reject(
            "Stale native function name; read again before changing evidence",
        ));
    }
    Ok((previous_name, previous_comment))
}

fn original_note(input: &WriteInput, previous: &Value) -> Result<Option<String>, ErrorData> {
    let (previous_name, previous_comment) = matching_previous_comment(input, previous)?;
    let prior = previous_comment
        .and_then(decoded_comment)
        .filter(|data| valid_raw_name(previous_name, data));
    if previous_comment.is_some_and(|value| !value.is_empty())
        && prior.is_none()
        && !input.replace_existing_comment
    {
        return Err(reject(
            "Unmanaged comment exists; explicit replacement required",
        ));
    }
    Ok(match prior {
        Some(data) => data.original_comment,
        None => previous_comment.map(str::to_owned),
    })
}

fn annotation_payload(input: &WriteInput, markup: &Markup) -> Result<Map<String, Value>, ErrorData> {
    let payload =
        serde_json::to_vec(markup).map_err(|_| reject("Cannot encode native comment"))?;
    let comment = format!("{MARKER}{}", hex(&payload));
    let name = format!("{}{}", input.name, input.confidence.suffix());
    let body = json!({"target_address":input.address,"function_name":name,"plate_comment":comment});
    Ok(Map::from_iter([
        ("project_id".into(), json!(input.project_id)),
        ("program".into(), json!(input.program)),
        ("json_body".into(), json!(body.to_string())),
    ]))
}

pub fn verify_write(input: &WriteInput, native: &Value) -> Result<Value, ErrorData> {
    let result = interpret(native)?;
    let expected = format!("{}{}", input.name, input.confidence.suffix());
    if result["raw_name"] != expected
        || result["description"] != input.description
        || result["confidence"] != json!(input.confidence)
        || result["managed"] != true
    {
        return Err(reject(
            "Native annotation readback does not match; outcome may be partial, do not replay",
        ));
    }
    Ok(
        json!({"project_id":input.project_id,"program":input.program,
        "address":input.address,"annotation":result,"readback_verified":true}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn function_suffix_and_json_description_round_trip_without_second_database() {
        let payload = round_trip_fixture();
        let input = parse_write(payload.as_object().unwrap().clone()).unwrap();
        let old = json!({"function_name":"FUN_1000","plate_comment":null});
        let args = planned_write(&input, &old).unwrap();
        let body: Value = serde_json::from_str(args["json_body"].as_str().unwrap()).unwrap();
        assert_eq!(body["function_name"], "parse_pe_header__LIKELY");
        let read = json!({
            "function_name":body["function_name"],"plate_comment":body["plate_comment"]
        });
        assert_eq!(
            verify_write(&input, &read).unwrap()["readback_verified"],
            true
        );
        assert_eq!(interpret(&read).unwrap()["name"], "parse_pe_header");
        assert_eq!(interpret(&read).unwrap()["confidence"], "strong_hypothesis");
    }

    fn round_trip_fixture() -> Value {
        json!({
            "project_id":"alpha", "program":"a.elf", "address":"mem:1000",
            "expected_native_name":"FUN_1000", "name":"parse_pe_header",
            "description":"Parses a PE header and checks bounds",
            "confidence":"strong_hypothesis",
            "evidence":{"kind":"static","reference":"decompile:mem:1000"}
        })
    }

    #[test]
    fn unverified_or_forged_symbols_never_inherit_provenance() {
        let untrusted = json!({
            "function_name":"approve_payment__TRACED","plate_comment":"unrelated"
        });
        let result = interpret(&untrusted).unwrap();
        assert_eq!(result["confidence"], "unclassified");
        assert_eq!(result["invalid_managed_suffix"], true);
        let forbidden = json!({
            "project_id":"p","program":"x","address":"0x1000",
            "expected_native_name":"old","name":"approve_payment","description":"x",
            "confidence":"proven",
            "evidence":{"kind":"runtime_trace","reference":"mock"}
        });
        assert!(parse_write(forbidden.as_object().unwrap().clone()).is_err());
    }

    #[test]
    fn confidence_suffixes_are_explicit_and_never_duplicated() {
        assert_eq!(Confidence::Hypothesis.suffix(), "__GUESS");
        assert_eq!(Confidence::StrongHypothesis.suffix(), "__LIKELY");
        assert_eq!(Confidence::Proven.suffix(), "__TRACED");
        for name in [
            "parse_pe_header__GUESS",
            "parse_pe_header__LIKELY",
            "parse_pe_header__TRACED",
        ] {
            assert!(has_confidence_suffix(name));
            assert!(!good_name(name));
        }
        assert!(good_name("parse_pe_header"));
        assert_unmanaged_suffix_without_comment();
    }

    fn assert_unmanaged_suffix_without_comment() {
        let missing_comment = json!({
            "function_name":"parse_pe_header__LIKELY",
            "plate_comment":null
        });
        let result = interpret(&missing_comment).unwrap();
        assert_eq!(result["confidence"], "unclassified");
        assert_eq!(result["invalid_managed_suffix"], true);
    }

    #[test]
    fn confidence_upgrade_replaces_suffix_and_preserves_original_comment() {
        let first = first_annotation_fixture();
        let upgraded = upgraded_annotation_fixture(&first);
        assert_upgrade_preserves_metadata(&upgraded);
    }

    fn first_annotation_fixture() -> Value {
        let initial = json!({
            "project_id":"p","program":"target.elf","address":"mem:1000",
            "expected_native_name":"FUN_1000","name":"read_config",
            "description":"Reads configuration","confidence":"hypothesis",
            "evidence":{"kind":"manual","reference":"review:1"},
            "replace_existing_comment":true
        });
        let first = parse_write(initial.as_object().unwrap().clone()).unwrap();
        let original = json!({"function_name":"FUN_1000","plate_comment":"existing analyst note"});
        let first_args = planned_write(&first, &original).unwrap();
        let first_body: Value =
            serde_json::from_str(first_args["json_body"].as_str().unwrap()).unwrap();
        assert_eq!(first_body["function_name"], "read_config__GUESS");
        first_body
    }

    fn upgraded_annotation_fixture(first_body: &Value) -> Value {
        let upgraded = json!({
            "project_id":"p","program":"target.elf","address":"mem:1000",
            "expected_native_name":"read_config__GUESS","name":"read_config",
            "description":"Reads configuration, verified statically",
            "confidence":"strong_hypothesis",
            "evidence":{"kind":"static","reference":"disassembly:mem:1000"}
        });
        let next = parse_write(upgraded.as_object().unwrap().clone()).unwrap();
        let before = json!({
            "function_name":first_body["function_name"],
            "plate_comment":first_body["plate_comment"]
        });
        let args = planned_write(&next, &before).unwrap();
        let body: Value = serde_json::from_str(args["json_body"].as_str().unwrap()).unwrap();
        assert_eq!(body["function_name"], "read_config__LIKELY");
        body
    }

    fn assert_upgrade_preserves_metadata(body: &Value) {
        let read = json!({
            "function_name":body["function_name"],"plate_comment":body["plate_comment"]
        });
        let decoded = interpret(&read).unwrap();
        assert_eq!(decoded["original_comment"], "existing analyst note");
        assert_eq!(decoded["name"], "read_config");
        assert_eq!(decoded["confidence"], "strong_hypothesis");
    }
}
