//! Typed, phase-aware PI dependency expressions. These are dispatch predicates,
//! not inter-program CALL edges.
use std::collections::BTreeSet;

use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const MAX_TERMS: usize = 256;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Pei,
    Dxe,
    Mm,
}

impl Phase {
    pub fn from_section(path: &str) -> Result<Self> {
        if path.ends_with(".pie.depex") || path.ends_with(".pei.depex") {
            Ok(Self::Pei)
        } else if path.ends_with(".dxe.depex") {
            Ok(Self::Dxe)
        } else if path.ends_with(".smm.depex") || path.ends_with(".mm.depex") {
            Ok(Self::Mm)
        } else {
            bail!("unknown dependency section phase")
        }
    }

    pub fn compatible_file_type(self, ffs_type: u8) -> bool {
        match self {
            Self::Pei => matches!(ffs_type, 4 | 6 | 8),
            Self::Dxe => matches!(ffs_type, 5 | 7 | 8 | 12),
            Self::Mm => matches!(ffs_type, 10 | 12..=15),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", content = "guid", rename_all = "snake_case")]
pub enum Operation {
    Before(Uuid),
    After(Uuid),
    Push(Uuid),
    And,
    Or,
    Not,
    True,
    False,
    End,
    Sor,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Token {
    pub offset: u32,
    pub operation: Operation,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Expression {
    pub phase: Phase,
    pub tokens: Vec<Token>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Evaluation {
    Ready,
    Waiting,
    ScheduleRequired,
    OrderingConstraint,
}

impl Expression {
    pub fn parse(phase: Phase, data: &[u8]) -> Result<Self> {
        ensure!(
            data.len() <= MAX_TERMS * 17 + 2,
            "dependency expression exceeds bound"
        );
        let mut tokens = Vec::new();
        let mut cursor = 0;
        while let Some(&opcode) = data.get(cursor) {
            let offset = cursor as u32;
            cursor += 1;
            let operation = match opcode {
                0..=2 => {
                    let bytes: [u8; 16] = data
                        .get(cursor..cursor + 16)
                        .ok_or_else(|| anyhow::anyhow!("truncated dependency GUID"))?
                        .try_into()?;
                    cursor += 16;
                    let guid = Uuid::from_bytes_le(bytes);
                    match opcode {
                        0 => Operation::Before(guid),
                        1 => Operation::After(guid),
                        _ => Operation::Push(guid),
                    }
                }
                3 => Operation::And,
                4 => Operation::Or,
                5 => Operation::Not,
                6 => Operation::True,
                7 => Operation::False,
                8 => Operation::End,
                9 => Operation::Sor,
                _ => bail!("unknown dependency opcode {opcode:#x} at {offset:#x}"),
            };
            tokens.push(Token { offset, operation });
            ensure!(
                tokens.len() <= MAX_TERMS + 2,
                "dependency term limit exceeded"
            );
        }
        let expression = Self { phase, tokens };
        expression.validate()?;
        Ok(expression)
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.tokens.is_empty() && self.tokens.len() <= MAX_TERMS + 2,
            "invalid expression length"
        );
        let mut offset = 0;
        for token in &self.tokens {
            ensure!(token.offset == offset, "invalid opcode offset");
            offset += if matches!(
                token.operation,
                Operation::Before(_) | Operation::After(_) | Operation::Push(_)
            ) {
                17
            } else {
                1
            };
        }
        ensure!(
            self.tokens
                .last()
                .is_some_and(|t| t.operation == Operation::End),
            "missing END"
        );
        if matches!(
            self.tokens[0].operation,
            Operation::Before(_) | Operation::After(_)
        ) {
            ensure!(
                self.phase != Phase::Pei && self.tokens.len() == 2,
                "invalid ordering expression"
            );
            return Ok(());
        }
        let mut depth = 0_usize;
        let mut terms = 0;
        for (index, token) in self.tokens[..self.tokens.len() - 1].iter().enumerate() {
            match token.operation {
                Operation::Push(_) | Operation::True | Operation::False => depth += 1,
                Operation::And | Operation::Or => {
                    ensure!(depth >= 2, "dependency stack underflow");
                    depth -= 1;
                }
                Operation::Not => ensure!(depth > 0, "dependency stack underflow"),
                Operation::Sor => {
                    ensure!(
                        index == 0 && self.phase == Phase::Dxe,
                        "SOR is only allowed at the start of DXE predicates"
                    );
                    continue;
                }
                _ => bail!("unexpected control opcode inside predicate"),
            }
            terms += 1;
        }
        ensure!(
            terms <= MAX_TERMS && depth == 1,
            "invalid final dependency stack"
        );
        Ok(())
    }

    pub fn evaluate(&self, installed: &BTreeSet<Uuid>, scheduled: bool) -> Result<Evaluation> {
        self.validate()?;
        let mut stack = Vec::new();
        for token in &self.tokens {
            match token.operation {
                Operation::Before(_) | Operation::After(_) => {
                    return Ok(Evaluation::OrderingConstraint);
                }
                Operation::Sor if !scheduled => return Ok(Evaluation::ScheduleRequired),
                Operation::Sor => (),
                Operation::Push(guid) => stack.push(installed.contains(&guid)),
                Operation::True => stack.push(true),
                Operation::False => stack.push(false),
                Operation::Not => {
                    let last = stack.last_mut().expect("validated expression");
                    *last = !*last;
                }
                Operation::And | Operation::Or => {
                    let right = stack.pop().expect("validated expression");
                    let left = stack.last_mut().expect("validated expression");
                    *left = if token.operation == Operation::And {
                        *left && right
                    } else {
                        *left || right
                    };
                }
                Operation::End => {
                    return Ok(if stack[0] {
                        Evaluation::Ready
                    } else {
                        Evaluation::Waiting
                    });
                }
            }
        }
        bail!("missing END")
    }

    /// Conservative positive GUIDs required whenever the predicate is true.
    /// OR alternatives and negated requirements are not unconditional edges.
    pub fn mandatory_positive(&self) -> Result<BTreeSet<Uuid>> {
        self.validate()?;
        type Conditions = (BTreeSet<Uuid>, BTreeSet<Uuid>);
        let mut stack: Vec<Conditions> = Vec::new();
        for token in &self.tokens {
            match token.operation {
                Operation::Before(_) | Operation::After(_) => return Ok(BTreeSet::new()),
                Operation::Push(guid) => stack.push((BTreeSet::from([guid]), BTreeSet::new())),
                Operation::True | Operation::False => stack.push(Conditions::default()),
                Operation::Not => {
                    let top = stack.last_mut().expect("validated expression");
                    std::mem::swap(&mut top.0, &mut top.1);
                }
                Operation::And | Operation::Or => {
                    let (rt, rf) = stack.pop().expect("validated expression");
                    let (lt, lf) = stack.pop().expect("validated expression");
                    let merged = if token.operation == Operation::And {
                        (
                            lt.union(&rt).copied().collect(),
                            lf.intersection(&rf).copied().collect(),
                        )
                    } else {
                        (
                            lt.intersection(&rt).copied().collect(),
                            lf.union(&rf).copied().collect(),
                        )
                    };
                    stack.push(merged);
                }
                Operation::Sor => (),
                Operation::End => return Ok(stack.pop().expect("validated expression").0),
            }
        }
        bail!("missing END")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn push(guid: Uuid) -> Vec<u8> {
        [vec![2], guid.to_bytes_le().to_vec()].concat()
    }

    #[test]
    fn boolean_conditions_preserve_alternatives_and_negation() {
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        let c = Uuid::from_u128(3);
        // (a OR b) AND NOT c
        let bytes = [push(a), push(b), vec![4], push(c), vec![5, 3, 8]].concat();
        let expr = Expression::parse(Phase::Pei, &bytes).unwrap();
        assert_eq!(
            expr.evaluate(&BTreeSet::from([a]), false).unwrap(),
            Evaluation::Ready
        );
        assert_eq!(
            expr.evaluate(&BTreeSet::from([b, c]), false).unwrap(),
            Evaluation::Waiting
        );
        assert!(expr.mandatory_positive().unwrap().is_empty());
        let bytes = [push(a), push(b), vec![3, 8]].concat();
        assert_eq!(
            Expression::parse(Phase::Pei, &bytes)
                .unwrap()
                .mandatory_positive()
                .unwrap(),
            BTreeSet::from([a, b])
        );
        let double_not = [push(a), vec![5, 5, 8]].concat();
        assert_eq!(
            Expression::parse(Phase::Pei, &double_not)
                .unwrap()
                .mandatory_positive()
                .unwrap(),
            BTreeSet::from([a])
        );
    }

    #[test]
    fn ordering_and_scheduled_dispatch_are_not_calls() {
        let guid = Uuid::from_u128(42);
        for opcode in [0, 1] {
            let bytes = [vec![opcode], guid.to_bytes_le().to_vec(), vec![8]].concat();
            let expr = Expression::parse(Phase::Dxe, &bytes).unwrap();
            assert_eq!(
                expr.evaluate(&BTreeSet::new(), true).unwrap(),
                Evaluation::OrderingConstraint
            );
            assert!(Expression::parse(Phase::Pei, &bytes).is_err());
            assert!(Expression::parse(Phase::Mm, &bytes).is_ok());
        }
        let expr = Expression::parse(Phase::Dxe, &[9, 6, 8]).unwrap();
        assert_eq!(
            expr.evaluate(&BTreeSet::new(), false).unwrap(),
            Evaluation::ScheduleRequired
        );
        assert_eq!(
            expr.evaluate(&BTreeSet::new(), true).unwrap(),
            Evaluation::Ready
        );
        assert!(Expression::parse(Phase::Mm, &[9, 6, 8]).is_err());
    }

    #[test]
    fn malformed_expressions_are_rejected() {
        for bytes in [
            &[][..],
            &[2, 1],
            &[3, 8],
            &[6, 6, 8],
            &[8],
            &[6],
            &[6, 8, 0],
            &[6, 9, 8],
            &[9, 8],
            &[255, 8],
        ] {
            assert!(Expression::parse(Phase::Dxe, bytes).is_err(), "{bytes:?}");
        }
    }
}
