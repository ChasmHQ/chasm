//! The `vm.assert*` family.
//!
//! Ported from `src/chasm_debugger/cheatcodes/assertions.py`. forge-std's `*Decimal`
//! and `*ApproxEq*` wrappers call the cheatcode unconditionally and expect the VM to do
//! the comparison, so these implement it for real and revert with forge's message shape.
//! All 116 overloads are registered programmatically from an op x type matrix and share
//! the `assert` family, so `help cheatcodes` prints one row instead of 116.

use num_bigint::{BigInt, BigUint, Sign};

use crate::abi::AbiValue;

use super::cheats::{arg_bool, arg_uint};
use super::registry::{CheatContext, CheatError, CheatSpec, FmtValue, Handler, fmt_value, handler, push, relative_scale};
use super::util::bigint_from_word;

const ASSERT_FAMILY: &str = "assert";

/// The types forge-std asserts over, each also in its array form.
const ASSERT_TYPES: [&str; 7] = ["bool", "uint256", "int256", "address", "bytes32", "string", "bytes"];

const ORDER_OPS: [(&str, &str); 4] = [
    ("assertGt", "<="),
    ("assertGe", "<"),
    ("assertLt", ">="),
    ("assertLe", ">"),
];

fn fail(message: String, err: Option<String>) -> CheatError {
    match err {
        Some(err) if !err.is_empty() => CheatError::new(format!("{err}: {message}")),
        _ => CheatError::new(format!("assertion failed: {message}")),
    }
}

fn tail_err(context: &CheatContext<'_>, index: usize) -> Option<String> {
    context.args.get(index).map(|value| fmt_value(&FmtValue::from_abi(value), None))
}

fn numeric(context: &CheatContext<'_>, index: usize) -> Result<BigInt, CheatError> {
    match context.args.get(index) {
        Some(AbiValue::Uint(word)) => Ok(BigInt::from(BigUint::from_bytes_be(&word.to_be_bytes::<32>()))),
        Some(AbiValue::Int(word, bits)) => Ok(bigint_from_word(*word, *bits)),
        _ => Err(CheatError::classed("TypeError", "assertion value is not an integer")),
    }
}

fn decimals_arg(context: &CheatContext<'_>, index: usize) -> Result<u64, CheatError> {
    Ok(arg_uint(context, index)?.to::<u64>())
}

fn fmt_abi(value: &AbiValue, decimals: Option<u64>) -> String {
    fmt_value(&FmtValue::from_abi(value), decimals)
}

fn equality(operation: &'static str, decimal: bool) -> Handler {
    handler(move |context| {
        let left = &context.args[0];
        let right = &context.args[1];
        let decimals = if decimal { Some(decimals_arg(context, 2)?) } else { None };
        let err = tail_err(context, if decimal { 3 } else { 2 });
        let equal = left == right;
        if operation == "assertEq" && !equal {
            return Err(fail(format!("{} != {}", fmt_abi(left, decimals), fmt_abi(right, decimals)), err));
        }
        if operation == "assertNotEq" && equal {
            return Err(fail(format!("{} == {}", fmt_abi(left, decimals), fmt_abi(right, decimals)), err));
        }
        Ok(None)
    })
}

fn ordering(operation: &'static str, violated: &'static str, decimal: bool) -> Handler {
    handler(move |context| {
        let left = numeric(context, 0)?;
        let right = numeric(context, 1)?;
        let decimals = if decimal { Some(decimals_arg(context, 2)?) } else { None };
        let err = tail_err(context, if decimal { 3 } else { 2 });
        let holds = match operation {
            "assertGt" => left > right,
            "assertGe" => left >= right,
            "assertLt" => left < right,
            _ => left <= right,
        };
        if !holds {
            let left_text = fmt_value(&FmtValue::Int(left), decimals);
            let right_text = fmt_value(&FmtValue::Int(right), decimals);
            return Err(fail(format!("{left_text} {violated} {right_text}"), err));
        }
        Ok(None)
    })
}

fn approx(relative: bool, decimal: bool) -> Handler {
    handler(move |context| {
        let left = numeric(context, 0)?;
        let right = numeric(context, 1)?;
        let limit_word = arg_uint(context, 2)?;
        let limit = BigUint::from_bytes_be(&limit_word.to_be_bytes::<32>());
        let decimals = if decimal { Some(decimals_arg(context, 3)?) } else { None };
        let err = tail_err(context, if decimal { 4 } else { 3 });
        let delta = if left >= right { &left - &right } else { &right - &left };
        if relative {
            let magnitude = right.magnitude();
            let actual: Option<BigUint> = if right.sign() == Sign::NoSign {
                if delta == BigInt::from(0) { Some(BigUint::from(0u32)) } else { None }
            } else {
                Some(delta.magnitude().clone() * relative_scale() / magnitude)
            };
            let exceeds = match &actual {
                None => true,
                Some(actual) => actual > &limit,
            };
            if exceeds {
                let shown = match &actual {
                    None => "undefined".to_string(),
                    Some(actual) => format!("{}%", fmt_value(&FmtValue::Int(BigInt::from_biguint(Sign::Plus, actual.clone())), Some(16))),
                };
                let limit_text = fmt_value(&FmtValue::Int(BigInt::from_biguint(Sign::Plus, limit)), Some(16));
                return Err(fail(
                    format!(
                        "{} !~= {} (max delta: {limit_text}%, real delta: {shown})",
                        fmt_value(&FmtValue::Int(left), decimals),
                        fmt_value(&FmtValue::Int(right), decimals)
                    ),
                    err,
                ));
            }
        } else {
            let limit_signed = BigInt::from_biguint(Sign::Plus, limit.clone());
            if delta > limit_signed {
                let limit_text = fmt_value(&FmtValue::Int(BigInt::from_biguint(Sign::Plus, limit)), decimals);
                return Err(fail(
                    format!(
                        "{} !~= {} (max delta: {limit_text}, real delta: {})",
                        fmt_value(&FmtValue::Int(left), decimals),
                        fmt_value(&FmtValue::Int(right), decimals),
                        fmt_value(&FmtValue::Int(delta), decimals)
                    ),
                    err,
                ));
            }
        }
        Ok(None)
    })
}

fn boolean(expected: bool) -> Handler {
    handler(move |context| {
        let err = tail_err(context, 1);
        if arg_bool(context, 0)? != expected {
            return Err(CheatError::new(err.unwrap_or_else(|| "assertion failed".to_string())));
        }
        Ok(None)
    })
}

fn register_one(specs: &mut Vec<CheatSpec>, signature: &str, handler: Handler, doc: &str) {
    push(specs, signature, &[], doc, ASSERT_FAMILY, handler);
}

pub fn register(specs: &mut Vec<CheatSpec>) {
    for (expected, name) in [(true, "assertTrue"), (false, "assertFalse")] {
        let doc = format!("revert unless the value is {}", if expected { "True" } else { "False" });
        register_one(specs, &format!("{name}(bool)"), boolean(expected), &doc);
        register_one(specs, &format!("{name}(bool,string)"), boolean(expected), &doc);
    }

    for operation in ["assertEq", "assertNotEq"] {
        let relation = if operation == "assertEq" { "equal" } else { "different" };
        for base in ASSERT_TYPES {
            for kind in [base.to_string(), format!("{base}[]")] {
                let doc = format!("revert unless {relation}");
                register_one(specs, &format!("{operation}({kind},{kind})"), equality(operation, false), &doc);
                register_one(specs, &format!("{operation}({kind},{kind},string)"), equality(operation, false), &doc);
            }
        }
        for kind in ["uint256", "int256"] {
            let doc = format!("revert unless {relation}, printing fixed-point values");
            register_one(specs, &format!("{operation}Decimal({kind},{kind},uint256)"), equality(operation, true), &doc);
            register_one(specs, &format!("{operation}Decimal({kind},{kind},uint256,string)"), equality(operation, true), &doc);
        }
    }

    for (operation, violated) in ORDER_OPS {
        for kind in ["uint256", "int256"] {
            register_one(specs, &format!("{operation}({kind},{kind})"), ordering(operation, violated, false), "revert unless the order holds");
            register_one(specs, &format!("{operation}({kind},{kind},string)"), ordering(operation, violated, false), "revert unless the order holds");
            register_one(
                specs,
                &format!("{operation}Decimal({kind},{kind},uint256)"),
                ordering(operation, violated, true),
                "revert unless the order holds, printing fixed-point values",
            );
            register_one(
                specs,
                &format!("{operation}Decimal({kind},{kind},uint256,string)"),
                ordering(operation, violated, true),
                "revert unless the order holds, printing fixed-point values",
            );
        }
    }

    for (name, relative) in [("assertApproxEqAbs", false), ("assertApproxEqRel", true)] {
        let limit = if !relative { "max delta" } else { "max relative delta (1e18 = 100%)" };
        let plain_doc = format!("revert past the {limit}");
        let decimal_doc = format!("revert past the {limit}, printing fixed-point values");
        for kind in ["uint256", "int256"] {
            register_one(specs, &format!("{name}({kind},{kind},uint256)"), approx(relative, false), &plain_doc);
            register_one(specs, &format!("{name}({kind},{kind},uint256,string)"), approx(relative, false), &plain_doc);
            register_one(specs, &format!("{name}Decimal({kind},{kind},uint256,uint256)"), approx(relative, true), &decimal_doc);
            register_one(specs, &format!("{name}Decimal({kind},{kind},uint256,uint256,string)"), approx(relative, true), &decimal_doc);
        }
    }
}
