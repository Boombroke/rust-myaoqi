use crate::avm2::Multiname;
use crate::avm2::activation::Activation;
use crate::avm2::error::{Error, make_error_1001};
use crate::avm2::method::{Method, MethodKind, ParamConfig};
use crate::avm2::object::{ClassObject, FunctionObject};
use crate::avm2::scope::ScopeChain;
use crate::avm2::traits::TraitKind;
use crate::avm2::value::Value;
use crate::string::WString;
use gc_arena::{Collect, Gc};
use std::borrow::Cow;
use std::cell::Cell;
use std::collections::VecDeque;
use std::fmt;
use std::mem::DropGuard;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};

const RECORD_OFF: u8 = 0;
const RECORD_QUEUE: u8 = 1;
const RECORD_EVOLUTION: u8 = 2;
static AOQI_RECORD_OUTBOUND_XT: AtomicU8 = AtomicU8::new(RECORD_OFF);
static AOQI_RECORDED_XTS: OnceLock<Mutex<VecDeque<(String, String, crate::external::Value)>>> =
    OnceLock::new();

/// Enables or disables zero-cost live AVM2 interception of Aoqi Legend's
/// `SocketClient.sendXtMessage(xtName, cmd, paramObj)` calls (used for
/// MyPura-compatible "录制常规 / 录制重置" protocol recording before FlasCC encryption).
pub fn set_aoqi_record_outbound_xt(enabled: bool) {
    AOQI_RECORD_OUTBOUND_XT.store(if enabled { RECORD_QUEUE } else { RECORD_OFF }, Ordering::Relaxed);
    if !enabled {
        if let Some(q) = AOQI_RECORDED_XTS.get() {
            if let Ok(mut guard) = q.lock() {
                guard.clear();
            }
        }
    }
}

/// During an explicit evolution watch, other traffic never enters the recorder.
/// The caller uses set_aoqi_record_outbound_xt(false) to disarm and flush it.
pub fn watch_aoqi_evolution() {
    set_aoqi_record_outbound_xt(false);
    AOQI_RECORD_OUTBOUND_XT.store(RECORD_EVOLUTION, Ordering::Relaxed);
}

/// Drains all intercepted plaintext outbound `sendXtMessage` calls since the last drain.
pub fn drain_aoqi_recorded_xts() -> Vec<(String, String, crate::external::Value)> {
    let Some(q) = AOQI_RECORDED_XTS.get() else {
        return Vec::new();
    };
    let Ok(mut guard) = q.lock() else {
        return Vec::new();
    };
    guard.drain(..).collect()
}

/// Represents a bound method.
#[derive(Clone, Collect)]
#[collect(no_drop)]
pub struct BoundMethod<'gc> {
    /// The method code to execute from a given ABC file.
    method: Method<'gc>,

    /// The scope this method was defined in.
    scope: ScopeChain<'gc>,

    /// The receiver that this function is always called with.
    ///
    /// If `None`, then the receiver provided by the caller is used. A
    /// `Some` value indicates a bound executable.
    ///
    /// This should never be `Value::Null` or `Value::Undefined`.
    bound_receiver: Option<Value<'gc>>,

    /// The superclass of the bound class for this method.
    ///
    /// The `bound_superclass` is the superclass of the class that defined
    /// this method. If `None`, then there is no defining class and `super`
    /// operations should be invalid.
    bound_superclass: Option<ClassObject<'gc>>,
}

impl<'gc> BoundMethod<'gc> {
    pub fn from_method(
        method: Method<'gc>,
        scope: ScopeChain<'gc>,
        receiver: Option<Value<'gc>>,
        superclass: Option<ClassObject<'gc>>,
    ) -> Self {
        Self {
            method,
            scope,
            bound_receiver: receiver,
            bound_superclass: superclass,
        }
    }

    pub fn exec(
        &self,
        unbound_receiver: Value<'gc>,
        arguments: FunctionArgs<'_, 'gc>,
        activation: &mut Activation<'_, 'gc>,
        callee: Option<FunctionObject<'gc>>,
    ) -> Result<Value<'gc>, Error<'gc>> {
        let receiver = if let Some(receiver) = self.bound_receiver {
            receiver
        } else if matches!(unbound_receiver, Value::Null | Value::Undefined) {
            self.scope
                .get(0)
                .expect("No global scope for function call")
                .values()
        } else {
            unbound_receiver
        };

        exec(
            self.method,
            self.scope,
            receiver,
            self.bound_superclass,
            arguments,
            activation,
            callee,
        )
    }

    pub fn as_method(&self) -> Method<'gc> {
        self.method
    }

    pub fn bound_receiver(&self) -> Option<Value<'gc>> {
        self.bound_receiver
    }

    pub fn debug_full_name(&self) -> WString {
        let mut output = WString::new();
        display_function(&mut output, self.as_method());
        output
    }

    pub fn signature(&self) -> &[ParamConfig<'gc>] {
        self.method.signature()
    }

    pub fn is_variadic(&self) -> bool {
        self.method.is_variadic()
    }

    pub fn return_type(&self) -> Option<Gc<'gc, Multiname<'gc>>> {
        self.method.return_type()
    }
}

#[derive(Clone, Copy)]
pub enum FunctionArgs<'a, 'gc: 'a> {
    AsCellArgs(&'a [Cell<Value<'gc>>]),
    AsArgs(&'a [Value<'gc>]),
}

impl<'a, 'gc> FunctionArgs<'a, 'gc> {
    pub fn empty() -> Self {
        FunctionArgs::AsArgs(&[])
    }

    pub fn from_slice(args: &'a [Value<'gc>]) -> Self {
        FunctionArgs::AsArgs(args)
    }

    pub fn from_cell_slice(args: &'a [Cell<Value<'gc>>]) -> Self {
        FunctionArgs::AsCellArgs(args)
    }

    pub fn to_slice(self) -> Cow<'a, [Value<'gc>]> {
        match self {
            FunctionArgs::AsCellArgs(arguments) => {
                Cow::Owned(arguments.iter().map(|o| o.get()).collect::<Vec<_>>())
            }
            FunctionArgs::AsArgs(arguments) => Cow::Borrowed(arguments),
        }
    }

    pub fn to_vec(self) -> Vec<Value<'gc>> {
        match self {
            FunctionArgs::AsCellArgs(arguments) => {
                arguments.iter().map(|o| o.get()).collect::<Vec<_>>()
            }
            FunctionArgs::AsArgs(arguments) => arguments.to_vec(),
        }
    }

    pub fn get_at(self, index: usize) -> Value<'gc> {
        match self {
            FunctionArgs::AsCellArgs(arguments) => arguments[index].get(),
            FunctionArgs::AsArgs(arguments) => arguments[index],
        }
    }

    pub fn iter(self) -> FunctionArgsIter<'a, 'gc> {
        FunctionArgsIter {
            args: self,
            next: 0,
            back: self.len(),
        }
    }

    pub fn len(self) -> usize {
        match self {
            FunctionArgs::AsCellArgs(arguments) => arguments.len(),
            FunctionArgs::AsArgs(arguments) => arguments.len(),
        }
    }

    pub fn is_empty(self) -> bool {
        self.len() == 0
    }
}

impl<'a, 'gc> IntoIterator for FunctionArgs<'a, 'gc> {
    type Item = Value<'gc>;
    type IntoIter = FunctionArgsIter<'a, 'gc>;

    fn into_iter(self) -> Self::IntoIter {
        FunctionArgsIter {
            args: self,
            next: 0,
            back: self.len(),
        }
    }
}

pub struct FunctionArgsIter<'a, 'gc> {
    args: FunctionArgs<'a, 'gc>,
    next: usize,
    back: usize,
}

impl<'gc> Iterator for FunctionArgsIter<'_, 'gc> {
    type Item = Value<'gc>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.next >= self.back {
            None
        } else {
            self.next += 1;
            Some(self.args.get_at(self.next - 1))
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let size = self.back - self.next;
        (size, Some(size))
    }
}

impl DoubleEndedIterator for FunctionArgsIter<'_, '_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.next >= self.back {
            None
        } else {
            self.back -= 1;
            Some(self.args.get_at(self.back))
        }
    }
}

/// Execute a method.
///
/// The function will either be called directly if it is a Rust builtin, or
/// executed on the same AVM2 instance as the activation passed in here.
/// The value returned in either case will be provided here.
///
/// It is a panicking logic error to attempt to execute user code while any
/// reachable object is currently under a write lock.
///
/// Passed-in arguments will be conformed to the set of method parameters
/// declared on the function.
///
/// It is the caller's responsibility to ensure that the `receiver` passed
/// to this method is not Value::Null or Value::Undefined.
pub fn exec<'gc>(
    method: Method<'gc>,
    scope: ScopeChain<'gc>,
    receiver: Value<'gc>,
    bound_superclass: Option<ClassObject<'gc>>,
    user_arguments: FunctionArgs<'_, 'gc>,
    activation: &mut Activation<'_, 'gc>,
    callee: Option<FunctionObject<'gc>>,
) -> Result<Value<'gc>, Error<'gc>> {
    let mc = activation.gc();

    let caller_dxns = activation.default_xml_namespace();

    let ret = match method.method_kind() {
        MethodKind::Native { native_method, .. } => {
            let declared_arg_count = method.signature().len();

            // We must initialize the stack frame here so the lifetime works out
            let stack = activation.context.avm2.stack;
            let stack_frame = stack.get_frame(declared_arg_count);

            let caller_domain = activation.caller_domain();
            let caller_movie = activation.caller_movie();
            let mut activation = Activation::from_nothing(activation.context);

            // Clean up the stack frame and scope stack on every exit, including
            // unwinding after a panic.
            let mut activation = DropGuard::new(&mut activation, |activation| activation.cleanup());
            activation.init_from_builtin(
                method,
                scope,
                user_arguments,
                stack_frame,
                bound_superclass,
                caller_domain,
                caller_movie,
                caller_dxns,
            )?;

            // Retrieve the arguments from the Activation's stack frame.
            let args_vec: Vec<_>;
            let args = if method.is_variadic() {
                let signature = method.resolved_param_config();

                // We need to allocate a buffer, then put the coerced args into
                // it, then put the rest of the variadic args into it. We can't
                // just put them all on the AVM stack because ActionScript can
                // use `Function.apply` to call a method with a massive number
                // of arguments, which would overflow the AVM stack.
                args_vec = activation.collect_all_arguments(signature, user_arguments);

                FunctionArgs::from_slice(&args_vec)
            } else {
                // Non-variadic methods have exactly the number of declared
                // arguments as arguments, so we can just take a slice into the
                // Activation's stack frame.

                activation.get_args(declared_arg_count as u32)
            };

            #[cfg(feature = "tracy_avm")]
            let _span = {
                let mut name = WString::new();
                display_function(&mut name, method);
                let span = tracy_client::Client::running()
                    .expect("tracy_client should be running")
                    .span_alloc(None, &name.to_utf8_lossy(), "rust", 0, 0);
                span.emit_color(0x2c4980);
                span
            };

            activation.context.avm2.push_call(mc, method);

            native_method(&mut activation, receiver, args)
        }
        MethodKind::Bytecode { .. } => {
            if method.body().is_none() {
                return Err(make_error_1001(activation, method));
            }

            // We must initialize the stack frame here so the lifetime works out
            let stack = activation.context.avm2.stack;
            let stack_frame = stack.get_frame_for_method(method);

            // This used to be a one step called Activation::from_method,
            // but avoiding moving an Activation around helps perf
            let mut activation = Activation::from_nothing(activation.context);

            // Clean up the stack frame and scope stack on every exit, including
            // unwinding after a panic.
            let mut activation = DropGuard::new(&mut activation, |activation| activation.cleanup());
            activation.init_from_method(
                method,
                scope,
                receiver,
                user_arguments,
                stack_frame,
                bound_superclass,
                callee,
                caller_dxns,
            )?;

            #[cfg(feature = "tracy_avm")]
            let _span = {
                let mut name = WString::new();
                display_function(&mut name, method);
                let option = tracy_client::Client::running();
                let span = option.expect("tracy_client should be running").span_alloc(
                    None,
                    &name.to_utf8_lossy(),
                    method.owner_movie().url(),
                    line!(),
                    0,
                );
                span.emit_color(0x425fa1);
                span
            };

            activation.context.avm2.push_call(mc, method);

            // The star panel looks up this child when it refreshes its price tips.
            if user_arguments.len() >= 1
                && let Value::String(key) = user_arguments.get_at(0)
                && *key == *b"mcGenerator_0"
                && let Some(panel) = receiver.as_object()
            {
                use crate::avm2::TObject;
                let name = panel.instance_class().name();
                if *name.local_name() == *b"Sgsv3MainPanel"
                    && name.namespace().as_uri_opt().is_some_and(|ns| *ns == *b"mmo.stargodv3.view")
                {
                    activation.context.avm2.hunt_panel = Some(panel.downgrade());
                }
            }

            // Track native qualifying panels while they register/look up
            // controls. No global player state or retained AVM2 roots.
            if user_arguments.len() >= 1
                && let Value::String(key) = user_arguments.get_at(0)
                && (*key == *b"btnStartMatch" || *key == *b"btnReady"
                    || *key == *b"btnClose" || *key == *b"spResult.spMyFight")
                && let Some(panel) = receiver.as_object()
                && method.bound_class().is_some_and(|c| *c.name().local_name() == *b"AQGPanel")
            {
                use crate::avm2::TObject;
                let name = panel.instance_class().name();
                if let Some(ns) = name.namespace().as_uri_opt() {
                    if *name.local_name() == *b"QCMainPanel"
                        && *ns == *b"mmo.qualifyingcompetition.view.panel"
                    {
                        activation.context.avm2.ranked_panels[0] = Some(panel.downgrade());
                    } else if *name.local_name() == *b"QCFightPanel"
                        && *ns == *b"mmo.qualifyingcompetition.view.panel.fight"
                    {
                        activation.context.avm2.ranked_panels[1] = Some(panel.downgrade());
                    } else if *name.local_name() == *b"QCResultPanel"
                        && *ns == *b"mmo.qualifyingcompetition.view.panel.fight"
                    {
                        activation.context.avm2.ranked_panels[2] = Some(panel.downgrade());
                    } else if *name.local_name() == *b"QCFightDetailPanel"
                        && *ns == *b"mmo.qualifyingcompetition.view.panel.fight"
                    {
                        activation.context.avm2.ranked_panels[3] = Some(panel.downgrade());
                    }
                }
            }

            // Check the evolution command before scanning traits or converting arguments.
            let record_mode = AOQI_RECORD_OUTBOUND_XT.load(Ordering::Relaxed);
            if record_mode != RECORD_OFF && user_arguments.len() >= 2
                && (record_mode == RECORD_QUEUE || matches!(user_arguments.get_at(1), Value::String(s) if *s == *b"1022_1"))
            {
                let is_send_xt = method.bound_class().is_some_and(|cls| {
                    let cls_name = cls.name().local_name();
                    (*cls_name == *b"SocketClient" || (record_mode == RECORD_QUEUE && *cls_name == *b"SmartFoxClient"))
                        && cls.traits().iter().any(|t| {
                            t.as_method().is_some_and(|tm| tm == method)
                                && *t.name().local_name() == *b"sendXtMessage"
                        })
                });
                if is_send_xt {
                    if let Value::String(cmd_s) = user_arguments.get_at(1) {
                        // SocketClient can resolve the extension from a numeric
                        // command even when the caller supplies null or "".
                        let ext_str = match user_arguments.get_at(0) {
                            Value::String(s) => s.to_utf8_lossy().into_owned(),
                            _ => String::new(),
                        };
                        let cmd_str = cmd_s.to_utf8_lossy().into_owned();
                        if (record_mode == RECORD_EVOLUTION || !ext_str.is_empty()) && !cmd_str.is_empty() {
                            let param_val = if user_arguments.len() >= 3 {
                                crate::external::Value::from_avm2(
                                    &mut activation,
                                    user_arguments.get_at(2),
                                )
                                .unwrap_or(crate::external::Value::Null)
                            } else {
                                crate::external::Value::Null
                            };
                            let q =
                                AOQI_RECORDED_XTS.get_or_init(|| Mutex::new(VecDeque::new()));
                            if let Ok(mut guard) = q.lock() {
                                if guard.len() >= 64 {
                                    guard.pop_front();
                                }
                                guard.push_back((ext_str, cmd_str, param_val));
                            }
                        }
                    }
                }
            }

            activation.run_actions(method)
        }
    };
    activation.context.avm2.pop_call(mc);
    ret
}

impl fmt::Debug for BoundMethod<'_> {
    fn fmt(&self, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt.debug_struct("BoundMethod")
            .field("method", &self.method)
            .field("scope", &self.scope)
            .field("receiver", &self.bound_receiver)
            .finish()
    }
}

pub fn display_function(output: &mut WString, method: Method) {
    let bound_class = method.bound_class();

    if let Some(bound_class) = bound_class {
        // Only classes in public namespaces are printed with their namespace;
        // internal and private classes are printed with just their local name.
        let name = bound_class.name();
        if name.namespace().is_public() {
            output.push_str(&name.to_qualified_name_no_mc());
        } else {
            output.push_str(&name.local_name());
        }
    }

    // NOTE: The name of a bytecode method refers to the name of the trait that contains the method,
    // rather than the name of the method itself.
    if let Some(bound_class) = bound_class {
        if bound_class.instance_init() == Some(method) {
            if bound_class.is_c_class() {
                // If the associated class is a c_class, its initializer
                // method is a class initializer.
                output.push_utf8("cinit");
            }
            // We purposely do nothing for instance initializers
        } else {
            let mut method_trait = None;

            for t in bound_class.traits() {
                if t.as_method().is_some_and(|tm| tm == method) {
                    method_trait = Some(t);
                    break;
                }
            }

            if let Some(method_trait) = method_trait {
                output.push_char('/');
                match method_trait.kind() {
                    TraitKind::Setter { .. } => output.push_utf8("set "),
                    TraitKind::Getter { .. } => output.push_utf8("get "),
                    _ => (),
                }
                if method_trait.name().namespace().is_public() {
                    output.push_str(&method_trait.name().to_qualified_name_no_mc());
                } else {
                    output.push_str(&method_trait.name().local_name());
                }
            } else if let Some(method_name) = method.method_name()
                && !method_name.is_empty()
            {
                // Last resort if we can't find a name anywhere else.
                // SWF's with debug information will provide a method name attached
                // to the method definition, so we can use that.
                output.push_char('/');
                output.push_utf8(&method_name);
            }
            // TODO: What happens if we can't find the trait?
        }
    } else if method.is_function()
        && let Some(method_name) = method.method_name()
    {
        output.push_utf8("Function/");

        if !method_name.is_empty() {
            output.push_utf8(&method_name);
        } else {
            output.push_utf8("<anonymous>");
        }
    } else {
        output.push_utf8("MethodInfo-");
        output.push_utf8(&method.abc_method_index().to_string());
    }

    output.push_utf8("()");
}
