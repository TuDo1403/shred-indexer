//! Just enough of an EVM to run the slot reader's bytes: the fourteen opcodes it uses, and a panic on any
//! other, so that the bytes cannot grow an opcode this oracle does not know.
#![allow(clippy::unwrap_used, missing_docs, dead_code, unreachable_pub)]

use std::collections::BTreeMap;

use alloy::primitives::U256;

/// Runs `code` on `calldata` over `storage` (a slot it does not hold reads zero) and returns the data of its
/// `RETURN`.
pub fn run(code: &[u8], calldata: &[u8], storage: &BTreeMap<U256, U256>) -> Vec<u8> {
    let jumpdests = jumpdests(code);
    let (mut stack, mut memory, mut pc): (Vec<U256>, Vec<u8>, usize) = (Vec::new(), Vec::new(), 0);
    let jump = |to: U256| {
        let to = usize::try_from(to).unwrap();
        assert!(
            jumpdests.get(to).copied().unwrap_or(false),
            "jump to {to}, not a JUMPDEST"
        );
        to
    };
    loop {
        match code[pc] {
            // PUSH1
            0x60 => {
                stack.push(U256::from(code[pc + 1]));
                pc += 2;
                continue;
            }
            // JUMPDEST
            0x5b => {}
            // DUP1, DUP2
            0x80 => stack.push(stack[stack.len() - 1]),
            0x81 => stack.push(stack[stack.len() - 2]),
            // CALLDATASIZE
            0x36 => stack.push(U256::from(calldata.len())),
            // GT: the top is the left operand
            0x11 => {
                let (a, b) = (stack.pop().unwrap(), stack.pop().unwrap());
                stack.push(U256::from(u8::from(a > b)));
            }
            // ISZERO
            0x15 => {
                let a = stack.pop().unwrap();
                stack.push(U256::from(u8::from(a.is_zero())));
            }
            // JUMPI: the destination is the top, the condition under it
            0x57 => {
                let (to, condition) = (stack.pop().unwrap(), stack.pop().unwrap());
                if !condition.is_zero() {
                    pc = jump(to);
                    continue;
                }
            }
            // JUMP
            0x56 => {
                pc = jump(stack.pop().unwrap());
                continue;
            }
            // CALLDATALOAD: 32 bytes from the offset, zero past the end
            0x35 => {
                let at = usize::try_from(stack.pop().unwrap()).unwrap();
                let mut word = [0u8; 32];
                for (i, byte) in word.iter_mut().enumerate() {
                    *byte = calldata.get(at + i).copied().unwrap_or(0);
                }
                stack.push(U256::from_be_bytes(word));
            }
            // SLOAD
            0x54 => {
                let slot = stack.pop().unwrap();
                stack.push(storage.get(&slot).copied().unwrap_or_default());
            }
            // MSTORE: the offset is the top, the value under it
            0x52 => {
                let (at, value) = (
                    usize::try_from(stack.pop().unwrap()).unwrap(),
                    stack.pop().unwrap(),
                );
                grow(&mut memory, at + 32);
                memory[at..at + 32].copy_from_slice(&value.to_be_bytes::<32>());
            }
            // ADD
            0x01 => {
                let (a, b) = (stack.pop().unwrap(), stack.pop().unwrap());
                stack.push(a.wrapping_add(b));
            }
            // RETURN: the offset is the top, the size under it
            0xf3 => {
                let (at, size) = (
                    usize::try_from(stack.pop().unwrap()).unwrap(),
                    usize::try_from(stack.pop().unwrap()).unwrap(),
                );
                grow(&mut memory, at + size);
                return memory[at..at + size].to_vec();
            }
            other => panic!("opcode {other:#04x} at {pc} is not one the reader uses"),
        }
        pc += 1;
    }
}

/// Memory grows with zeros, to a whole number of words.
fn grow(memory: &mut Vec<u8>, to: usize) {
    if memory.len() < to {
        memory.resize(to.div_ceil(32) * 32, 0);
    }
}

/// Which offsets of `code` are a `JUMPDEST` and not the data of a `PUSH1`.
fn jumpdests(code: &[u8]) -> Vec<bool> {
    let (mut marks, mut pc) = (vec![false; code.len()], 0);
    while pc < code.len() {
        match code[pc] {
            0x5b => marks[pc] = true,
            0x60 => pc += 1,
            _ => {}
        }
        pc += 1;
    }
    marks
}
