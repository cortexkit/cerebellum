use std::fmt;
use wasmi::{
    errors::LimiterError, CompilationMode, Config, EnforcedLimits, Engine, ExternType, Linker,
    ResourceLimiter, Store, ValType,
};

const MAX_MEMORY_BYTES: usize = 64 * 1024 * 1024;
const MAX_TABLE_ELEMENTS: usize = 10_000;
// Cap each encoded function body before translation: deeply nested controls
// allocate much more compiler memory than their input bytes.
pub(crate) const MAX_FUNCTION_BODY_BYTES: usize = 1024 * 1024;
const ABI_PARAMS: [ValType; 4] = [ValType::I32; 4];

/// A compiled ability whose imports, exports and initial state passed sandbox checks.
#[derive(Debug)]
pub struct Module {
    pub(crate) wasm: wasmi::Module,
    #[cfg(test)]
    pub(crate) fuel: (u64, u64),
}

/// The module did not satisfy the sandbox's load rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoadError;

impl LoadError {
    pub const fn code(&self) -> &'static str {
        "ability_module_invalid"
    }
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for LoadError {}

impl Module {
    /// Validates and compiles binary WebAssembly without running guest code.
    pub fn load(bytes: &[u8]) -> Result<Self, LoadError> {
        check_section_limits(bytes).ok_or(LoadError)?;
        let engine = Engine::new(&sandbox_config());
        let wasm = wasmi::Module::new(&engine, bytes).map_err(|_| LoadError)?;
        let module = Self {
            wasm,
            #[cfg(test)]
            fuel: (crate::ABILITY_FUEL, crate::ABILITY_FUEL_SLICE),
        };
        module.check_abi()?;
        module.check_initial_state()?;
        Ok(module)
    }

    #[cfg(test)]
    pub(crate) fn load_with_fuel(bytes: &[u8], total: u64, slice: u64) -> Result<Self, LoadError> {
        assert!(total > 0 && slice > 0);
        let mut module = Self::load(bytes)?;
        module.fuel = (total, slice);
        Ok(module)
    }

    fn check_abi(&self) -> Result<(), LoadError> {
        let mut imports = self.wasm.imports();
        if imports.len() > 1
            || imports.any(|import| {
                import.module() != "ck"
                    || import.name() != "call"
                    || !has_signature(import.ty(), &ABI_PARAMS, &[ValType::I64])
            })
        {
            return Err(LoadError);
        }
        let (Some(ExternType::Memory(_)), Some(alloc), Some(invoke)) = (
            self.wasm.get_export("memory"),
            self.wasm.get_export("ck_alloc"),
            self.wasm.get_export("ck_invoke"),
        ) else {
            return Err(LoadError);
        };
        if !has_signature(&alloc, &[ValType::I32], &[ValType::I32])
            || !has_signature(&invoke, &ABI_PARAMS, &[ValType::I64])
        {
            return Err(LoadError);
        }
        Ok(())
    }

    fn check_initial_state(&self) -> Result<(), LoadError> {
        let engine = self.wasm.engine();
        let mut store = Store::new(engine, SandboxLimits);
        store.limiter(|limits| limits);
        let mut linker = Linker::new(engine);
        linker
            .func_wrap(
                "ck",
                "call",
                |_: i32, _: i32, _: i32, _: i32| -> Result<i64, wasmi::Error> {
                    Err(wasmi::Error::new("load does not allow host calls"))
                },
            )
            .map_err(|_| LoadError)?;
        // Wasmi applies active data and element segments only when instantiating.
        // The start section was rejected before compilation, so no guest function runs.
        linker
            .instantiate_and_start(&mut store, &self.wasm)
            .map_err(|_| LoadError)?;
        Ok(())
    }
}

fn has_signature(ty: &ExternType, params: &[ValType], results: &[ValType]) -> bool {
    matches!(ty, ExternType::Func(func) if func.params() == params && func.results() == results)
}

fn sandbox_config() -> Config {
    let mut config = Config::default();
    // The pinned Wasmi version enables several proposals by default. Memory64
    // and SIMD are disabled in Cargo, and the settings below constrain validation.
    config
        // Eager translation keeps the first and later invocations on the same fuel budget.
        .compilation_mode(CompilationMode::Eager)
        // Bound compiler work before a store (and its invocation fuel) exists.
        .enforced_limits(EnforcedLimits::strict())
        // The ability ABI does not use metadata such as debug or name sections.
        .ignore_custom_sections(true)
        .consume_fuel(true)
        .floats(true)
        .wasm_mutable_global(true)
        .wasm_sign_extension(true)
        .wasm_bulk_memory(true)
        .wasm_saturating_float_to_int(false)
        .wasm_multi_value(false)
        .wasm_multi_memory(false)
        .wasm_reference_types(false)
        .wasm_tail_call(false)
        .wasm_extended_const(false)
        .wasm_custom_page_sizes(false)
        .wasm_wide_arithmetic(false);
    config
}

// Wasmi does not expose start-section presence or body sizes without compiling.
// Only inspect section framing here; Wasmi validates the actual section contents.
fn check_section_limits(bytes: &[u8]) -> Option<()> {
    let mut sections = bytes.strip_prefix(b"\0asm\x01\0\0\0")?;
    while let Some((&id, rest)) = sections.split_first() {
        sections = rest;
        let len = read_u32_leb(&mut sections)?;
        let payload = sections.get(..len)?;
        if id == 8 {
            return None;
        }
        if id == 10 {
            check_code_section(payload)?;
        }
        sections = sections.get(len..)?;
    }
    Some(())
}

fn check_code_section(mut bytes: &[u8]) -> Option<()> {
    let bodies = read_u32_leb(&mut bytes)?;
    for _ in 0..bodies {
        let len = read_u32_leb(&mut bytes)?;
        if len > MAX_FUNCTION_BODY_BYTES {
            return None;
        }
        bytes = bytes.get(len..)?;
    }
    Some(())
}

fn read_u32_leb(bytes: &mut &[u8]) -> Option<usize> {
    // This is an unsigned 32-bit LEB128 (7 bits per byte, low bits first,
    // high bit set on every byte but the last), including non-minimal encodings.
    let mut len = 0u32;
    for shift in (0..32).step_by(7) {
        let (&byte, rest) = bytes.split_first()?;
        *bytes = rest;
        if shift == 28 && byte > 0x0f {
            return None;
        }
        len |= u32::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return usize::try_from(len).ok();
        }
    }
    None
}

pub(crate) struct SandboxLimits;

impl ResourceLimiter for SandboxLimits {
    fn memory_growing(
        &mut self,
        _: usize,
        desired: usize,
        _: Option<usize>,
    ) -> Result<bool, LimiterError> {
        // Wasmi rejects impossible wasm32 sizes before consulting the limiter.
        // Requests that reach it and exceed the host cap must trap, not return -1.
        if desired > MAX_MEMORY_BYTES {
            return Err(LimiterError::ResourceLimiterDeniedAllocation);
        }
        Ok(true)
    }

    fn table_growing(
        &mut self,
        _: usize,
        _: usize,
        maximum: Option<usize>,
    ) -> Result<bool, LimiterError> {
        Ok(maximum.is_some_and(|max| max <= MAX_TABLE_ELEMENTS))
    }

    fn instances(&self) -> usize {
        1
    }

    fn tables(&self) -> usize {
        1
    }

    fn memories(&self) -> usize {
        1
    }
}
