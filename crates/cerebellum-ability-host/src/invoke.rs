use std::{fmt, time::Instant};

use wasmi::{
    errors::HostError, Error as WasmiError, Linker, Memory, Store, TrapCode, TypedFunc,
    TypedResumableCall, TypedResumableCallHostTrap, Val, WasmResults,
};

use crate::{abi, load::SandboxLimits, reply::Wait, CallHandler, CallKind, Cancel, Module};

#[cfg(test)]
#[path = "invoke_tests.rs"]
mod tests;

/// Total guest fuel shared by `ck_invoke` and all `ck_alloc` calls in one invocation.
pub const ABILITY_FUEL: u64 = 2_000_000_000;
/// Fuel interval for checking the wall deadline and cancellation during guest execution.
pub const ABILITY_FUEL_SLICE: u64 = 10_000_000;
const MAX_HOST_CALLS: u32 = 500;

/// The terminal result and the number of building-block requests dispatched.
#[derive(Debug, PartialEq, Eq)]
pub struct Outcome {
    pub host_calls: u32,
    pub result: Result<Vec<u8>, InvokeError>,
}

/// Why an invocation ended without delivering a validated guest reply.
#[derive(Debug, PartialEq, Eq)]
pub enum InvokeError {
    AbiViolation,
    InputTooLarge,
    OutputTooLarge,
    FuelExhausted,
    MemoryLimit,
    HostCallLimit,
    Deadline,
    Cancelled,
    Aborted { code: String },
    Trapped { kind: TrapKind },
}

/// A trap classification without guest-provided text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrapKind {
    Wasm(TrapCode),
    Runtime,
}

impl InvokeError {
    /// Returns the outcome category. For `Aborted`, the call handler's own code is in the variant.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::AbiViolation => "ability_abi_violation",
            Self::InputTooLarge => "ability_input_too_large",
            Self::OutputTooLarge => "ability_output_too_large",
            Self::FuelExhausted => "ability_fuel_exhausted",
            Self::MemoryLimit => "ability_memory_limit",
            Self::HostCallLimit => "ability_host_call_limit",
            Self::Deadline => "ability_deadline",
            Self::Cancelled => "cancelled",
            Self::Aborted { .. } => "aborted",
            Self::Trapped { .. } => "trapped",
        }
    }
}

impl fmt::Display for InvokeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for InvokeError {}

impl Module {
    /// Runs one invocation on the current thread, using a fresh guest instance.
    pub fn invoke(
        &self,
        op: &str,
        input: &[u8],
        deadline: Instant,
        cancel: &Cancel,
        handler: &dyn CallHandler,
    ) -> Outcome {
        let mut host_calls = 0;
        let result = (|| {
            cancel.check(deadline)?;
            if input.len() > abi::MAX_BYTES {
                return Err(InvokeError::InputTooLarge);
            }
            let wait = Wait::new(cancel, deadline);
            let mut execution = Execution::new(self, wait, handler)?;
            let result = execution.run(op, input);
            host_calls = execution.host_calls;
            result
        })();
        Outcome { host_calls, result }
    }
}

type InvokeFunc = TypedFunc<(i32, i32, i32, i32), i64>;

struct Execution<'a> {
    wait: Wait<'a>,
    handler: &'a dyn CallHandler,
    store: Store<SandboxLimits>,
    memory: Memory,
    alloc: TypedFunc<i32, i32>,
    invoke: InvokeFunc,
    fuel_reserve: u64,
    fuel_slice: u64,
    host_calls: u32,
    #[cfg(test)]
    after_slice: Option<&'a dyn Fn()>,
}

impl<'a> Execution<'a> {
    fn new(
        module: &Module,
        wait: Wait<'a>,
        handler: &'a dyn CallHandler,
    ) -> Result<Self, InvokeError> {
        wait.check()?;
        #[cfg(not(test))]
        let (total, fuel_slice) = (ABILITY_FUEL, ABILITY_FUEL_SLICE);
        #[cfg(test)]
        let (total, fuel_slice) = module.fuel;
        let initial_fuel = total.min(fuel_slice);
        let engine = module.wasm.engine();
        let mut store = Store::new(engine, SandboxLimits);
        store.limiter(|limits| limits);
        store.set_fuel(initial_fuel).map_err(wasm_error)?;
        let mut linker = Linker::new(engine);
        linker
            .func_wrap("ck", "call", suspend_for_call)
            .map_err(|_| RUNTIME_TRAP)?;
        let instance = linker
            .instantiate_and_start(&mut store, &module.wasm)
            .map_err(wasm_error)?;
        Ok(Self {
            wait,
            handler,
            memory: instance.get_memory(&store, "memory").ok_or(RUNTIME_TRAP)?,
            alloc: instance
                .get_typed_func(&store, "ck_alloc")
                .map_err(wasm_error)?,
            invoke: instance
                .get_typed_func(&store, "ck_invoke")
                .map_err(wasm_error)?,
            store,
            fuel_reserve: total - initial_fuel,
            fuel_slice,
            host_calls: 0,
            #[cfg(test)]
            after_slice: None,
        })
    }

    fn run(&mut self, op: &str, input: &[u8]) -> Result<Vec<u8>, InvokeError> {
        let op_len = u32::try_from(op.len()).map_err(|_| InvokeError::AbiViolation)?;
        let input_len = input.len() as u32;
        let op_ptr = self.allocate(op_len)?;
        let input_ptr = self.allocate(input_len)?;
        self.write(op_ptr, op.as_bytes())?;
        self.write(input_ptr, input)?;
        self.wait.check()?;
        let mut step = self.invoke.call_resumable(
            &mut self.store,
            (
                op_ptr as i32,
                op_len as i32,
                input_ptr as i32,
                input_len as i32,
            ),
        );
        loop {
            match self.drive(step)? {
                GuestStop::Finished(packed) => {
                    let (ptr, len) = abi::unpack(packed);
                    abi::output_size(len)?;
                    let reply = self.read(ptr, len)?;
                    abi::validate_reply(reply)?;
                    self.wait.check()?;
                    return Ok(reply.to_vec());
                }
                GuestStop::HostCall(suspended) => {
                    let args = suspended
                        .host_error()
                        .downcast_ref::<CallArgs>()
                        .ok_or(RUNTIME_TRAP)?;
                    let packed = self.host_call(*args)?;
                    self.wait.check()?;
                    step = suspended.resume(&mut self.store, &[Val::I64(packed)]);
                }
            }
        }
    }

    fn allocate(&mut self, len: u32) -> Result<u32, InvokeError> {
        self.wait.check()?;
        let step = self.alloc.call_resumable(&mut self.store, len as i32);
        match self.drive(step)? {
            GuestStop::Finished(ptr) => {
                let ptr = ptr as u32;
                abi::range(ptr, len, self.memory.data_size(&self.store))?;
                Ok(ptr)
            }
            // The import yields before reading memory, so a call from an allocator never dispatches.
            GuestStop::HostCall(_) => Err(InvokeError::AbiViolation),
        }
    }

    fn read(&self, ptr: u32, len: u32) -> Result<&[u8], InvokeError> {
        let data = self.memory.data(&self.store);
        Ok(&data[abi::range(ptr, len, data.len())?])
    }

    fn write(&mut self, ptr: u32, bytes: &[u8]) -> Result<(), InvokeError> {
        self.memory
            .write(&mut self.store, ptr as usize, bytes)
            .map_err(|_| InvokeError::AbiViolation)
    }

    fn host_call(&mut self, args: CallArgs) -> Result<i64, InvokeError> {
        let CallArgs {
            kind_ptr,
            kind_len,
            req_ptr,
            req_len,
        } = args;
        abi::output_size(req_len)?;
        let kind = match self.read(kind_ptr, kind_len)? {
            b"computer" => CallKind::Computer,
            b"browser" => CallKind::Browser,
            b"store" => CallKind::Store,
            _ => return Err(InvokeError::AbiViolation),
        };
        let request = self.read(req_ptr, req_len)?;
        if self.host_calls == MAX_HOST_CALLS {
            return Err(InvokeError::HostCallLimit);
        }
        let request = request.to_vec();
        self.wait.check()?;
        self.host_calls += 1;
        self.handler.call(kind, request, self.wait.slot());
        let reply = self.wait.receive()?;
        let len = u32::try_from(reply.len()).map_err(|_| InvokeError::OutputTooLarge)?;
        abi::output_size(len)?;
        let ptr = self.allocate(len)?;
        self.write(ptr, &reply)?;
        Ok(abi::pack(ptr, len))
    }

    fn drive<R: WasmResults>(
        &mut self,
        mut step: Result<TypedResumableCall<R>, WasmiError>,
    ) -> Result<GuestStop<R>, InvokeError> {
        loop {
            self.wait.check()?;
            match step.map_err(wasm_error)? {
                TypedResumableCall::Finished(result) => return Ok(GuestStop::Finished(result)),
                TypedResumableCall::HostTrap(call) => return Ok(GuestStop::HostCall(call)),
                TypedResumableCall::OutOfFuel(suspended) => {
                    #[cfg(test)]
                    if let Some(after_slice) = self.after_slice {
                        after_slice();
                    }
                    self.wait.check()?;
                    let unused = self.store.get_fuel().map_err(wasm_error)?;
                    let remaining = unused + self.fuel_reserve;
                    let required = suspended.required_fuel();
                    if required > remaining {
                        return Err(InvokeError::FuelExhausted);
                    }
                    // Wasmi debits some operations as a unit. If one needs more than a slice,
                    // grant just that charge after checking for stop, still bounded by the total.
                    let next = remaining.min(self.fuel_slice.max(required));
                    self.fuel_reserve = remaining - next;
                    self.store.set_fuel(next).map_err(wasm_error)?;
                    step = suspended.resume(&mut self.store);
                }
            }
        }
    }
}

enum GuestStop<T> {
    Finished(T),
    HostCall(TypedResumableCallHostTrap<T>),
}

// Suspending the guest lets the host run the reply allocator with the same fuel budget,
// without calling back into a Wasmi store that is already executing the import.
fn suspend_for_call(
    kind_ptr: i32,
    kind_len: i32,
    req_ptr: i32,
    req_len: i32,
) -> Result<i64, WasmiError> {
    Err(WasmiError::host(CallArgs {
        kind_ptr: kind_ptr as u32,
        kind_len: kind_len as u32,
        req_ptr: req_ptr as u32,
        req_len: req_len as u32,
    }))
}

#[derive(Debug, Clone, Copy)]
struct CallArgs {
    kind_ptr: u32,
    kind_len: u32,
    req_ptr: u32,
    req_len: u32,
}

impl fmt::Display for CallArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ck.call suspended")
    }
}

impl HostError for CallArgs {}

const RUNTIME_TRAP: InvokeError = InvokeError::Trapped {
    kind: TrapKind::Runtime,
};

fn wasm_error(error: WasmiError) -> InvokeError {
    match error.as_trap_code() {
        Some(TrapCode::GrowthOperationLimited) => InvokeError::MemoryLimit,
        Some(TrapCode::OutOfFuel) => InvokeError::FuelExhausted,
        Some(code) => InvokeError::Trapped {
            kind: TrapKind::Wasm(code),
        },
        None => RUNTIME_TRAP,
    }
}
