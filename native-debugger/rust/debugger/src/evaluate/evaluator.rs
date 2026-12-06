//! Compiling and running Solidity expressions in a paused frame.
//!
//! Ported from `src/chasm_debugger/evaluate/evaluator.py`. Python borrows the real
//! compiler instead of interpreting Solidity: the expression is spliced into the paused
//! contract as `function __chasm_eval(...) returns (T)`, compiled, run against a state
//! snapshot, decoded and reverted. Everything that makes that work — the caches keyed
//! exactly as Python keys them, the type probe, `msg` rewriting, the error trimming — is
//! behaviour a user sees, so it is mirrored rather than redesigned.

use std::collections::{BTreeMap, HashMap};

use revm::primitives::{Address, U256};
use serde_json::Value;

use crate::abi::{AbiType, AbiValue};
use crate::artifact::{Artifact, Project};
use crate::compile::solc::{CompileError, compile_standard};
use crate::decode::decode_revert;
use crate::evaluate::EvalValue;
use crate::evaluate::bindings::{AvailableLocal, Binding, EVAL_FUNCTION, bindings_for, msg_bindings, rewrite_msg, unbindable_reference};
use crate::evaluate::injection::{PROBE_TYPE, abi_type_of, format_value, inject, normalise_type};

/// The expression could not be compiled, or it reverted.
#[derive(Clone, Debug)]
pub struct EvalError(pub String);

impl std::fmt::Display for EvalError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for EvalError {}

/// What the expression evaluated to, matching Python's `EvalResult`.
#[derive(Clone, Debug)]
pub struct EvalResult {
    pub expression: String,
    /// As declared, e.g. "string memory".
    pub type_name: String,
    /// As abi-decoded, e.g. "string".
    pub abi_type: String,
    pub value: Option<EvalValue>,
    pub display: String,
    pub raw: Vec<u8>,
    pub gas_used: u64,
    pub compile_ms: f64,
    pub kept: bool,
    pub void: bool,
}

/// What a bare `call` and a breakpoint condition ask for: a bool, not a result.
#[derive(Clone, Debug)]
pub enum EvalOutcome {
    Bool(bool),
    Result(EvalResult),
}

/// The frame facts the evaluator reads: Python's `frame`, `computation.calldata` and
/// `frame.sender`/`frame.value`.
pub struct EvalFrame<'a> {
    pub artifact: Option<&'a Artifact>,
    pub calldata: &'a [u8],
    pub sender: Address,
    pub value: U256,
}

/// The VM side: Python's `session.evaluate_code` and `computation.get_gas_remaining()`.
pub trait EvalHost {
    fn evaluate_call(&mut self, code: Vec<u8>, data: Vec<u8>, keep: bool) -> Result<chasm_revm_core::Evaluation, String>;
    fn gas_remaining(&self) -> u64;
    /// Immutable references make a fork's source differ from the code being run.
    fn fork_anchored(&self) -> bool {
        false
    }
}

pub struct Evaluator {
    project: Project,
    /// (qualified name, expression, parameters) -> (code, declared type)
    code_cache: HashMap<(String, String, String), (Vec<u8>, String)>,
    /// (qualified name, expression, parameters) -> declared type
    type_cache: HashMap<(String, String, String), Option<String>>,
    closure_cache: HashMap<String, Option<std::collections::BTreeSet<String>>>,
    contracts_by_id: Option<BTreeMap<i64, Value>>,
    pub compile_count: u64,
}

fn is_identifier(expression: &str) -> bool {
    let mut characters = expression.chars();
    let Some(first) = characters.next() else { return false };
    if !(first.is_ascii_alphabetic() || first == '_' || first == '$') {
        return false;
    }
    characters.all(|character| character.is_ascii_alphanumeric() || character == '_' || character == '$')
}

impl Evaluator {
    pub fn new(project: Project) -> Self {
        Self { project, code_cache: HashMap::new(), type_cache: HashMap::new(), closure_cache: HashMap::new(), contracts_by_id: None, compile_count: 0 }
    }

    pub fn project(&self) -> &Project {
        &self.project
    }

    /// The source keys reachable from `source_key` by imports, or None when the graph
    /// cannot be read off the ASTs (which sends everything to solc).
    fn closure(&mut self, source_key: &str) -> Option<std::collections::BTreeSet<String>> {
        if let Some(cached) = self.closure_cache.get(source_key) {
            return cached.clone();
        }
        let mut seen = std::collections::BTreeSet::new();
        let mut queue = vec![source_key.to_string()];
        while let Some(key) = queue.pop() {
            if seen.contains(&key) {
                continue;
            }
            let Some(ast) = self.project.asts.get(&key) else {
                self.closure_cache.insert(source_key.to_string(), None);
                return None;
            };
            if !self.project.sources.contains_key(&key) {
                self.closure_cache.insert(source_key.to_string(), None);
                return None;
            }
            seen.insert(key);
            for node in ast.get("nodes").and_then(Value::as_array).into_iter().flatten() {
                if node.get("nodeType").and_then(Value::as_str) == Some("ImportDirective") {
                    if let Some(absolute) = node.get("absolutePath").and_then(Value::as_str) {
                        queue.push(absolute.to_string());
                    }
                }
            }
        }
        self.closure_cache.insert(source_key.to_string(), Some(seen.clone()));
        Some(seen)
    }

    fn sources_with(&mut self, artifact: &Artifact, expression: &str, return_type: Option<&str>, probe: bool, parameters: &str) -> Result<BTreeMap<String, String>, EvalError> {
        let keys = self.closure(&artifact.source_key);
        let mut sources: BTreeMap<String, String> = self
            .project
            .sources
            .iter()
            .filter(|(key, _)| keys.as_ref().is_none_or(|keys| keys.contains(*key)))
            .map(|(key, source)| (key.clone(), source.text.clone()))
            .collect();
        let Some(text) = sources.get(&artifact.source_key).cloned() else {
            return Err(EvalError(format!("no source available for {}", artifact.qualified_name())));
        };
        let injected = inject(&text, expression, return_type, artifact.source_range, probe, parameters).map_err(EvalError)?;
        sources.insert(artifact.source_key.clone(), injected);
        Ok(sources)
    }

    fn try_compile(&mut self, artifact: &Artifact, expression: &str, return_type: Option<&str>, probe: bool, parameters: &str) -> Result<Value, CompileError> {
        self.compile_count += 1;
        let settings = self.project.compiler_settings.clone();
        if settings.get("viaIR").and_then(Value::as_bool).unwrap_or(false) {
            return Err(CompileError::new("Solidity evaluation of viaIR build-info is not supported"));
        }
        let sources = self.sources_with(artifact, expression, return_type, probe, parameters).map_err(|error| CompileError::new(error.0))?;
        let settings = (!settings.is_null()).then_some(&settings);
        let output_selection = serde_json::json!({artifact.source_key.clone(): {artifact.name.clone(): ["evm.deployedBytecode.object"]}});
        let remappings: Option<Vec<String>> = (!self.project.remappings.is_empty()).then(|| self.project.remappings.clone());
        compile_standard(&sources, &self.project.solc_version, false, Some(output_selection), remappings.as_deref(), settings, None)
    }

    fn contract_nodes(&mut self) -> BTreeMap<i64, Value> {
        if let Some(nodes) = &self.contracts_by_id {
            return nodes.clone();
        }
        let mut nodes = BTreeMap::new();
        for ast in self.project.asts.values() {
            for node in ast.get("nodes").and_then(Value::as_array).into_iter().flatten() {
                if node.get("nodeType").and_then(Value::as_str) == Some("ContractDefinition") {
                    if let Some(id) = node.get("id").and_then(Value::as_i64) {
                        nodes.insert(id, node.clone());
                    }
                }
            }
        }
        self.contracts_by_id = Some(nodes.clone());
        nodes
    }

    /// The type of a bare identifier, without paying for the probe compile.
    fn known_type(&mut self, artifact: &Artifact, expression: &str, bindings: &[Binding]) -> Result<Option<String>, EvalError> {
        if !is_identifier(expression) {
            return Ok(None);
        }
        if let Some(binding) = bindings.iter().find(|binding| binding.name == expression) {
            return normalise_type(&binding.declared_type).map(Some).map_err(EvalError);
        }
        let nodes = self.contract_nodes();
        let Some(ast) = self.project.asts.get(&artifact.source_key) else { return Ok(None) };
        let own = ast.get("nodes").and_then(Value::as_array).into_iter().flatten().find(|node| {
            node.get("nodeType").and_then(Value::as_str) == Some("ContractDefinition") && node.get("name").and_then(Value::as_str) == Some(artifact.name.as_str())
        });
        let Some(own) = own else { return Ok(None) };
        // Linearized bases are C3 order, most derived first: the first declaration found
        // is the one that shadows.
        let mut bases: Vec<i64> = own.get("linearizedBaseContracts").and_then(Value::as_array).map(|ids| ids.iter().filter_map(Value::as_i64).collect()).unwrap_or_default();
        if bases.is_empty() {
            bases.extend(own.get("id").and_then(Value::as_i64));
        }
        for contract_id in bases {
            let Some(base) = nodes.get(&contract_id) else { continue };
            for node in base.get("nodes").and_then(Value::as_array).into_iter().flatten() {
                if node.get("nodeType").and_then(Value::as_str) == Some("VariableDeclaration")
                    && node.get("stateVariable").and_then(Value::as_bool) == Some(true)
                    && node.get("name").and_then(Value::as_str) == Some(expression)
                {
                    let Some(declared) = node.pointer("/typeDescriptions/typeString").and_then(Value::as_str) else { return Ok(None) };
                    return normalise_type(declared).map(Some).map_err(EvalError);
                }
            }
        }
        Ok(None)
    }

    fn infer_type(&mut self, artifact: &Artifact, expression: &str, parameters: &str, bindings: &[Binding]) -> Result<Option<String>, EvalError> {
        let key = (artifact.qualified_name(), expression.to_string(), parameters.to_string());
        if let Some(cached) = self.type_cache.get(&key) {
            return Ok(cached.clone());
        }
        if let Some(known) = self.known_type(artifact, expression, bindings)? {
            self.type_cache.insert(key, Some(known.clone()));
            return Ok(Some(known));
        }
        self.probe_type(artifact, expression, parameters)
    }

    /// Ask solc the expression's type by making it complain.
    fn probe_type(&mut self, artifact: &Artifact, expression: &str, parameters: &str) -> Result<Option<String>, EvalError> {
        let key = (artifact.qualified_name(), expression.to_string(), parameters.to_string());
        let result = match self.try_compile(artifact, expression, Some(PROBE_TYPE), true, parameters) {
            Err(error) => {
                let text = error.message;
                if let Some(captured) = type_error(&text) {
                    Some(normalise_type(&captured).map_err(EvalError)?)
                } else if is_void_error(&text) {
                    None
                } else {
                    return Err(EvalError(clean_solc_error(&text, expression)));
                }
            }
            // The probe compiled, which means the expression really is that struct.
            Ok(_) => return Err(EvalError("expression has an internal type that cannot be displayed".to_string())),
        };
        self.type_cache.insert(key, result.clone());
        Ok(result)
    }

    fn compiled(&mut self, artifact: &Artifact, expression: &str, parameters: &str, bindings: &[Binding]) -> Result<(Vec<u8>, Option<String>), EvalError> {
        // The parameter list is part of the key, not the values it carries: the same
        // expression over the same locals compiles once and is reused at every stop.
        let key = (artifact.qualified_name(), expression.to_string(), parameters.to_string());
        if let Some((code, declared)) = self.code_cache.get(&key) {
            return Ok((code.clone(), (!declared.is_empty()).then(|| declared.clone())));
        }
        let known = self.known_type(artifact, expression, bindings)?;
        let mut return_type = self.infer_type(artifact, expression, parameters, bindings)?;
        let out = match self.try_compile(artifact, expression, return_type.as_deref(), false, parameters) {
            Ok(out) => out,
            Err(error) => {
                if known.is_none() {
                    return Err(EvalError(clean_solc_error(&error.message, expression)));
                }
                // A type read off the AST is the only thing here that solc did not say
                // itself, so a failure to compile means the probe gets the last word.
                self.type_cache.remove(&key);
                return_type = self.probe_type(artifact, expression, parameters)?;
                match self.try_compile(artifact, expression, return_type.as_deref(), false, parameters) {
                    Ok(out) => out,
                    Err(retry) => return Err(EvalError(clean_solc_error(&retry.message, expression))),
                }
            }
        };
        let code_hex = out
            .pointer(&format!("/contracts/{}/{}", escape_pointer(&artifact.source_key), escape_pointer(&artifact.name)))
            .and_then(|contract| contract.pointer("/evm/deployedBytecode/object"))
            .and_then(Value::as_str)
            .ok_or_else(|| EvalError(format!("compiled output missing {}", artifact.name)))?;
        let code = crate::artifact::hex_decode(code_hex).map_err(|_| EvalError(format!("compiled output missing {}", artifact.name)))?;
        self.code_cache.insert(key, (code.clone(), return_type.clone().unwrap_or_default()));
        Ok((code, return_type))
    }

    /// Evaluate `expression` in the paused frame, as Python's `Evaluator.evaluate`.
    pub fn evaluate(&mut self, host: &mut dyn EvalHost, frame: &EvalFrame<'_>, expression: &str, keep: bool, want_bool: bool, bindings: &[AvailableLocal]) -> Result<EvalOutcome, EvalError> {
        // Python: `expression.strip().rstrip(";")`.
        let expression = expression.trim().trim_end_matches(';');
        if expression.is_empty() {
            return Err(EvalError("empty expression".to_string()));
        }
        let Some(artifact) = frame.artifact else {
            return Err(EvalError("no Solidity source for the contract in this frame; use the low-level views ($stack, $storage, x/) instead".to_string()));
        };
        if host.fork_anchored() && !artifact.immutable_references.is_empty() {
            return Err(EvalError("fork Solidity evaluation with immutable fields is not supported; use raw state views".to_string()));
        }
        if let Some(blocked) = unbindable_reference(expression, bindings) {
            return Err(EvalError(blocked));
        }
        // `expression` stays as typed, for the result and the history; `compiled` is the
        // same expression with msg.data/msg.sig turned into parameters.
        let (compiled, msg_fields) = rewrite_msg(expression);
        let mut bound = bindings_for(&compiled, bindings);
        bound.extend(msg_bindings(frame.calldata, &msg_fields));
        let parameters = parameter_list(&bound);

        let started = std::time::Instant::now();
        let (code, return_type) = self.compiled(artifact, &compiled, &parameters, &bound)?;
        let compile_ms = started.elapsed().as_secs_f64() * 1000.0;

        let calldata = call_data(&bound)?;
        let outcome = host.evaluate_call(code, calldata, keep).map_err(|error| EvalError(error))?;
        let raw = outcome.output.to_vec();
        if !outcome.success {
            let reason = decode_revert(&raw, Some(artifact.abi.as_slice()));
            return Err(EvalError(format!("expression {reason}")));
        }
        let Some(return_type) = return_type else {
            let result = EvalResult {
                expression: expression.to_string(),
                type_name: "void".to_string(),
                abi_type: String::new(),
                value: None,
                display: "<void>".to_string(),
                raw,
                gas_used: outcome.gas_used,
                compile_ms,
                kept: keep,
                void: true,
            };
            return Ok(if want_bool { EvalOutcome::Bool(true) } else { EvalOutcome::Result(result) });
        };
        let abi_type = abi_type_of(&return_type);
        let parsed = AbiType::parse(&abi_type).map_err(|error| EvalError(format!("could not decode {abi_type} from 0x{}: {error}", crate::artifact::hex_lower(&raw))))?;
        let decoded = crate::abi::decode(&[parsed], &raw).map_err(|error| EvalError(format!("could not decode {abi_type} from 0x{}: {error}", crate::artifact::hex_lower(&raw))))?;
        let value = abi_to_eval(&decoded[0]);
        if want_bool {
            return Ok(EvalOutcome::Bool(truthy(&decoded[0])));
        }
        let display = format_value(&value, &abi_type);
        Ok(EvalOutcome::Result(EvalResult { expression: expression.to_string(), type_name: return_type, abi_type, value: Some(value), display, raw, gas_used: outcome.gas_used, compile_ms, kept: keep, void: false }))
    }

    /// Backs `ptype`: the inference the evaluator already does.
    pub fn type_of(&mut self, host: &dyn EvalHost, frame: &EvalFrame<'_>, expression: &str, bindings: &[AvailableLocal]) -> Result<String, EvalError> {
        let artifact = frame.artifact.ok_or_else(|| EvalError("no Solidity source for the contract in this frame".to_string()))?;
        let expression = expression.trim().trim_end_matches(';');
        if let Some(blocked) = unbindable_reference(expression, bindings) {
            return Err(EvalError(blocked));
        }
        let (compiled, msg_fields) = rewrite_msg(expression);
        let mut bound = bindings_for(&compiled, bindings);
        bound.extend(msg_bindings(frame.calldata, &msg_fields));
        let parameters = parameter_list(&bound);
        let _ = host;
        Ok(self.infer_type(artifact, &compiled, &parameters, &bound)?.unwrap_or_else(|| "void".to_string()))
    }
}

fn escape_pointer(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

/// `_TYPE_ERROR`: the two ways solc phrases the mismatch.
///
/// Python's regex is `(?:Return argument type|Type)\s+(.+?)\s+is not implicitly
/// convertible to expected type`, searched anywhere in the diagnostic, so the capture
/// starts after the last such marker before the phrase.
fn type_error(text: &str) -> Option<String> {
    const PHRASE: &str = "is not implicitly convertible to expected type";
    for line in text.lines() {
        let Some(index) = line.find(PHRASE) else { continue };
        let head = &line[..index];
        for marker in ["Return argument type", "Type"] {
            if let Some(at) = head.find(marker) {
                let captured = head[at + marker.len()..].trim();
                if !captured.is_empty() {
                    return Some(captured.to_string());
                }
            }
        }
    }
    None
}

fn is_void_error(text: &str) -> bool {
    text.contains("Different number of arguments in return statement") || text.contains("Type tuple() is not implicitly convertible")
}

/// `_clean_solc_error`: trim solc's standard-json wall down to the message a user needs.
pub fn clean_solc_error(text: &str, expression: &str) -> String {
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        for prefix in ["TypeError:", "DeclarationError:", "ParserError:", "SyntaxError:"] {
            if let Some(rest) = line.strip_prefix(prefix) {
                return undo_msg_rewrite(&format!("{} (in `{expression}`)", rest.trim()));
            }
        }
    }
    undo_msg_rewrite(&format!("could not compile `{expression}`"))
}

/// Report the error against `msg.data`, not the parameter it was rewritten to.
fn undo_msg_rewrite(text: &str) -> String {
    let mut text = text.to_string();
    for field in ["data", "sig"] {
        if let Some((name, _, _)) = crate::evaluate::bindings::msg_field(field) {
            text = text.replace(name, &format!("msg.{field}"));
        }
    }
    text
}

pub fn parameter_list(bindings: &[Binding]) -> String {
    bindings.iter().map(Binding::parameter).collect::<Vec<_>>().join(", ")
}

/// Selector plus arguments for the injected function, as a real ABI call.
pub fn call_data(bindings: &[Binding]) -> Result<Vec<u8>, EvalError> {
    let types = bindings.iter().map(|binding| binding.abi_type.as_str()).collect::<Vec<_>>();
    let signature = format!("{EVAL_FUNCTION}({})", types.join(","));
    let selector = crate::console_log::selector(&signature);
    let parsed: Vec<AbiType> = bindings
        .iter()
        .map(|binding| AbiType::parse(&binding.abi_type).map_err(|error| EvalError(error)))
        .collect::<Result<_, _>>()?;
    let values: Vec<AbiValue> = bindings.iter().map(|binding| eval_to_abi(&binding.value, &binding.abi_type)).collect::<Result<_, _>>()?;
    let mut out = selector.to_vec();
    if !parsed.is_empty() {
        out.extend_from_slice(&crate::abi::encode(&parsed, &values).map_err(EvalError)?);
    }
    Ok(out)
}

fn eval_to_abi(value: &EvalValue, abi_type: &str) -> Result<AbiValue, EvalError> {
    if let EvalValue::List(items) = value {
        let inner = abi_type.strip_suffix(']').and_then(|inner| inner.rfind('[').map(|open| &inner[open + 1..])).unwrap_or("");
        let element = abi_type.find('[').map(|open| &abi_type[..open]).unwrap_or(abi_type);
        let _ = inner;
        return Ok(AbiValue::Array(items.iter().map(|item| eval_to_abi(item, element)).collect::<Result<_, _>>()?));
    }
    Ok(match (value, abi_type) {
        (EvalValue::Bool(flag), _) => AbiValue::Bool(*flag),
        (EvalValue::Text(text), "string") => AbiValue::Text(text.clone()),
        (EvalValue::Text(text), t) if t.starts_with("address") => AbiValue::Address(address_bytes(text)?),
        (EvalValue::Bytes(bytes), t) if t.starts_with("bytes") && t != "bytes" => AbiValue::FixedBytes(bytes.clone()),
        (EvalValue::Bytes(bytes), _) => AbiValue::Bytes(bytes.clone()),
        (EvalValue::Int(number), t) if t.starts_with("int") && *number < 0 => AbiValue::Int(signed_word((-(*number)) as u128, 256), 256),
        (EvalValue::Int(number), t) if t.starts_with("int") => AbiValue::Int(word_of_u128(*number as u128), 256),
        (EvalValue::Int(number), _) => AbiValue::Uint(word_of_u128(*number as u128)),
        (EvalValue::Word(word), t) if t.starts_with("int") => AbiValue::Int(*word, 256),
        (EvalValue::Word(word), _) => AbiValue::Uint(*word),
        (other, _) => return Err(EvalError(format!("cannot encode {other:?} as {abi_type}"))),
    })
}

fn word_of_u128(value: u128) -> U256 {
    U256::from(value)
}

fn signed_word(magnitude: u128, bits: usize) -> U256 {
    let mask = if bits >= 256 { U256::MAX } else { (U256::from(1u8) << bits) - U256::from(1u8) };
    (mask ^ U256::from(magnitude)) + U256::from(1u8)
}

fn address_bytes(text: &str) -> Result<[u8; 20], EvalError> {
    let digits = text.strip_prefix("0x").unwrap_or(text);
    let bytes = crate::artifact::hex_decode(digits).map_err(|_| EvalError(format!("invalid address {text}")))?;
    if bytes.len() != 20 {
        return Err(EvalError(format!("invalid address {text}")));
    }
    let mut out = [0u8; 20];
    out.copy_from_slice(&bytes);
    Ok(out)
}

/// ABI value -> the evaluator's value, formatted the way `_format_value` expects.
pub fn abi_to_eval(value: &AbiValue) -> EvalValue {
    match value {
        AbiValue::Uint(word) => word_value(*word),
        AbiValue::Int(word, bits) => {
            let signed = signed_parts(word, *bits);
            signed
        }
        AbiValue::Bool(flag) => EvalValue::Bool(*flag),
        // `eth_abi` hands Python a lowercase hex string; a decoded address formats the
        // same way whether it is read alone or inside a list.
        AbiValue::Address(bytes) => EvalValue::Text(format!("0x{}", crate::artifact::hex_lower(bytes))),
        AbiValue::FixedBytes(bytes) | AbiValue::Bytes(bytes) => EvalValue::Bytes(bytes.clone()),
        AbiValue::Text(text) => EvalValue::Text(text.clone()),
        AbiValue::Array(items) | AbiValue::Tuple(items) => EvalValue::List(items.iter().map(abi_to_eval).collect()),
    }
}

fn word_value(word: U256) -> EvalValue {
    match i128::try_from(word) {
        Ok(value) => EvalValue::Int(value),
        Err(_) => EvalValue::Word(word),
    }
}

fn signed_parts(word: &U256, bits: usize) -> EvalValue {
    let negative = bits < 256 && (*word >> (bits - 1)) & U256::from(1u8) == U256::from(1u8) || bits == 256 && (*word >> 255) == U256::from(1u8);
    if negative {
        let magnitude = (!*word).wrapping_add(U256::from(1u8));
        match i128::try_from(magnitude) {
            Ok(magnitude) => EvalValue::Int(-(magnitude as i128)),
            Err(_) => EvalValue::Negative(magnitude),
        }
    } else {
        word_value(*word)
    }
}

/// Python truthiness of a decoded value, for `want_bool`.
fn truthy(value: &AbiValue) -> bool {
    match value {
        AbiValue::Uint(word) | AbiValue::Int(word, _) => *word != U256::ZERO,
        AbiValue::Bool(flag) => *flag,
        AbiValue::Address(bytes) => bytes.iter().any(|byte| *byte != 0),
        AbiValue::FixedBytes(bytes) | AbiValue::Bytes(bytes) => !bytes.is_empty(),
        AbiValue::Text(text) => !text.is_empty(),
        AbiValue::Array(items) | AbiValue::Tuple(items) => !items.is_empty(),
    }
}
