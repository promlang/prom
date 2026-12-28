//! `prom build`: the flows of a project compiled ahead of time from their
//! typed IR, written to an object file with `cranelift-object`. The object
//! holds:
//!
//! - the machine code of each flow the typed native engine compiles, made
//!   by the same code generator as at run time (`tvm::ahead_of_time`); it
//!   holds no relocation;
//! - `prom_flows`: a table of each flow's fingerprint
//!   (`tvm::tnative::fingerprint`), the address of its code and where the
//!   flow starts in it, by which the program finds the code of each flow
//!   of the lowered program it carries;
//! - `prom_program`: the program itself (the files of the project, the
//!   flow to run, the project lowered, spec/tir-codec.md), which the
//!   runtime runs without lowering it, so the flows the native engine does
//!   not compile run on the typed virtual machine;
//! - `main`, which calls the runtime's entry point, `prom_rt_main`, with
//!   all that and with the address of `prom_rt_abi_<build>`: a symbol only
//!   a runtime of the same build of prom defines, so linking against
//!   another one fails instead of running code that does not fit it.

use super::super::Runtime;
use super::super::tvm::{ahead_of_time, host_isa};
use super::NativeObject;
use cranelift_codegen::ir::{AbiParam, InstBuilder, Signature, UserFuncName, types};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{DataDescription, FuncId, Linkage, Module, default_libcall_names};
use cranelift_object::{ObjectBuilder, ObjectModule};

/// The name of the symbol that says which build of prom a runtime is.
pub(crate) const ABI_SYMBOL: &str = concat!("prom_rt_abi_", env!("PROM_NATIVE_BUILD"));

fn err(e: impl std::fmt::Display) -> String {
    format!("cannot write the object file: {e}")
}

/// For `prom build`: the object file of a program whose flows are compiled
/// from their typed IR (spec/typed.md §6.2.1). The code of each
/// holds no relocation; the table finds it by its fingerprint
/// (`tvm::tnative::fingerprint`).
pub(crate) fn typed_object(rt: &Runtime, program: &[u8]) -> Result<NativeObject, String> {
    let isa = host_isa(true)?;
    let builder =
        ObjectBuilder::new(isa.clone(), "prom_program", default_libcall_names()).map_err(err)?;
    let mut module = ObjectModule::new(builder);
    let (machines, vm) = ahead_of_time(rt, &*isa);
    let mut sig = Signature::new(module.isa().default_call_conv());
    for _ in 0..4 {
        sig.params.push(AbiParam::new(types::I64));
    }
    sig.returns.push(AbiParam::new(types::I64));
    let mut table = vec![];
    for (fp, m) in machines {
        let name = format!("prom_typed_flow_{}", table.len());
        let id = module
            .declare_function(&name, Linkage::Local, &sig)
            .map_err(err)?;
        module
            .define_function_bytes(id, m.align, &m.bytes, &[])
            .map_err(err)?;
        table.push((fp, id, m.entry as u64));
    }
    let bytes = finish(module, &table, program)?;
    Ok(NativeObject {
        bytes,
        native_flows: table.len(),
        vm_flows: vm,
    })
}

/// The table of flows, the program and `main`, then the object's bytes.
fn finish(
    mut module: ObjectModule,
    table: &[(u128, FuncId, u64)],
    program: &[u8],
) -> Result<Vec<u8>, String> {
    let ptr = module.isa().pointer_type();
    let mut cx = module.make_context();
    let mut fctx = FunctionBuilderContext::new();
    // The table of flows: each entry its fingerprint (two words, low half
    // first), the address of its code and where the flow starts in it
    // (spec/typed.md §6.27).
    let flows = module
        .declare_data("prom_flows", Linkage::Local, true, false)
        .map_err(err)?;
    let mut d = DataDescription::new();
    let mut bytes = Vec::with_capacity(table.len() * 32 + 8);
    for (fp, _, entry) in table {
        bytes.extend_from_slice(&(*fp as u64).to_ne_bytes());
        bytes.extend_from_slice(&((*fp >> 64) as u64).to_ne_bytes());
        bytes.extend_from_slice(&[0; 8]);
        bytes.extend_from_slice(&entry.to_ne_bytes());
    }
    // Never empty: a symbol of size zero may share its address.
    bytes.extend_from_slice(&[0; 8]);
    d.define(bytes.into_boxed_slice());
    d.set_align(8);
    for (i, (_, id, _)) in table.iter().enumerate() {
        let f = module.declare_func_in_data(*id, &mut d);
        d.write_function_addr((i * 32 + 16) as u32, f);
    }
    module.define_data(flows, &d).map_err(err)?;

    // The program.
    let prog = module
        .declare_data("prom_program", Linkage::Local, false, false)
        .map_err(err)?;
    let mut d = DataDescription::new();
    let mut bytes = program.to_vec();
    bytes.push(0);
    d.define(bytes.into_boxed_slice());
    module.define_data(prog, &d).map_err(err)?;

    let abi = module
        .declare_data(ABI_SYMBOL, Linkage::Import, false, false)
        .map_err(err)?;

    // `int main(int argc, char **argv)`: returns what `prom_rt_main` does.
    let call_conv = module.isa().default_call_conv();
    let mut rt_sig = Signature::new(call_conv);
    rt_sig.params.push(AbiParam::new(types::I32));
    for t in [ptr, ptr, types::I64, ptr, types::I64, ptr] {
        rt_sig.params.push(AbiParam::new(t));
    }
    rt_sig.returns.push(AbiParam::new(types::I32));
    let rt_main = module
        .declare_function("prom_rt_main", Linkage::Import, &rt_sig)
        .map_err(err)?;
    let mut main_sig = Signature::new(call_conv);
    main_sig.params.push(AbiParam::new(types::I32));
    main_sig.params.push(AbiParam::new(ptr));
    main_sig.returns.push(AbiParam::new(types::I32));
    let main = module
        .declare_function("main", Linkage::Export, &main_sig)
        .map_err(err)?;
    cx.clear();
    cx.func.signature = main_sig;
    cx.func.name = UserFuncName::user(0, main.as_u32());
    {
        let mut b = FunctionBuilder::new(&mut cx.func, &mut fctx);
        let entry = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        let (argc, argv) = (b.block_params(entry)[0], b.block_params(entry)[1]);
        let prog_gv = module.declare_data_in_func(prog, b.func);
        let flows_gv = module.declare_data_in_func(flows, b.func);
        let abi_gv = module.declare_data_in_func(abi, b.func);
        let rt = module.declare_func_in_func(rt_main, b.func);
        let prog_at = b.ins().symbol_value(ptr, prog_gv);
        let len = b.ins().iconst(types::I64, program.len() as i64);
        let flows_at = b.ins().symbol_value(ptr, flows_gv);
        let n = b.ins().iconst(types::I64, table.len() as i64);
        let abi_at = b.ins().symbol_value(ptr, abi_gv);
        let call = b
            .ins()
            .call(rt, &[argc, argv, prog_at, len, flows_at, n, abi_at]);
        let r = b.inst_results(call)[0];
        b.ins().return_(&[r]);
        b.seal_all_blocks();
        b.finalize(module.isa().frontend_config());
    }
    module.define_function(main, &mut cx).map_err(err)?;

    module.finish().emit().map_err(err)
}
