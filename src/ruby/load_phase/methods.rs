//! Root helpers cannot replace the preloaded runtime or implicit protocol entry points.

use crate::ruby::protected_method;

// Object/Kernel names observed after Cucumber 10.2.0 loads on Ruby 4.0, plus eager runner hooks.
// Loop-mode globals exist with -n/-p even when absent from a normal method inventory.
// As with preloaded constant names, these cannot establish a fresh suite identity.
const PRELOADED_METHODS: &[&str] = &[
    "!",
    "!=",
    "!~",
    "<=>",
    "==",
    "===",
    "AfterAll",
    "AfterConfiguration",
    "Array",
    "BeforeAll",
    "BigDecimal",
    "Complex",
    "DelegateClass",
    "Digest",
    "Float",
    "Hash",
    "InstallPlugin",
    "Integer",
    "JSON",
    "Pathname",
    "Rational",
    "String",
    "URI",
    "__callee__",
    "__dir__",
    "__id__",
    "__method__",
    "__send__",
    "`",
    "abort",
    "at_exit",
    "autoload",
    "autoload?",
    "binding",
    "block_given?",
    "caller",
    "caller_locations",
    "catch",
    "chomp",
    "chop",
    "class",
    "clone",
    "define_singleton_method",
    "display",
    "dup",
    "enum_for",
    "eql?",
    "equal?",
    "eval",
    "exec",
    "exit",
    "exit!",
    "extend",
    "fail",
    "fork",
    "format",
    "freeze",
    "frozen?",
    "gem",
    "gem_original_require",
    "gets",
    "global_variables",
    "gsub",
    "hash",
    "if_nil",
    "initialize",
    "initialize_clone",
    "initialize_copy",
    "initialize_dup",
    "inspect",
    "instance_eval",
    "instance_exec",
    "instance_of?",
    "instance_variable_defined?",
    "instance_variable_get",
    "instance_variable_set",
    "instance_variables",
    "instance_variables_to_inspect",
    "is_a?",
    "iterator?",
    "itself",
    "j",
    "jj",
    "kind_of?",
    "lambda",
    "load",
    "local_variables",
    "loop",
    "method",
    "method_missing",
    "methods",
    "nil?",
    "object_id",
    "open",
    "p",
    "pp",
    "print",
    "printf",
    "private_methods",
    "proc",
    "protected_methods",
    "public_method",
    "public_methods",
    "public_send",
    "putc",
    "puts",
    "raise",
    "rand",
    "readline",
    "readlines",
    "remove_instance_variable",
    "require",
    "require_relative",
    "respond_to?",
    "respond_to_missing?",
    "select",
    "send",
    "set_trace_func",
    "singleton_class",
    "singleton_method",
    "singleton_method_added",
    "singleton_method_removed",
    "singleton_method_undefined",
    "singleton_methods",
    "sleep",
    "spawn",
    "sprintf",
    "srand",
    "sub",
    "syscall",
    "system",
    "tap",
    "test",
    "then",
    "throw",
    "to_enum",
    "to_json",
    "to_s",
    "to_yaml",
    "trace_var",
    "trap",
    "untrace_var",
    "warn",
    "yield_self",
];

/// Admits a fresh root method while leaving runtime, callback and conversion identities intact.
pub(super) fn ordinary_root_method(name: &str) -> bool {
    ordinary_method(name)
        && PRELOADED_METHODS.binary_search(&name).is_err()
        && !name.starts_with("to_")
        && !matches!(
            name,
            "deconstruct"
                | "deconstruct_keys"
                | "coerce"
                | "marshal_dump"
                | "marshal_load"
                | "_dump"
                | "_load"
                | "encode_with"
                | "init_with"
        )
}

/// Whether installing a method leaves registrar, mixin dispatch and load-time callbacks intact.
pub(in crate::ruby) fn ordinary_method(name: &str) -> bool {
    !protected_method(name)
        && !matches!(
            name,
            "include"
                | "extend"
                | "prepend"
                | "included"
                | "extended"
                | "prepended"
                | "append_features"
                | "extend_object"
                | "prepend_features"
                | "method_added"
                | "method_removed"
                | "method_undefined"
                | "singleton_method_added"
                | "singleton_method_removed"
                | "singleton_method_undefined"
                | "const_added"
                | "const_missing"
                | "inherited"
        )
}
