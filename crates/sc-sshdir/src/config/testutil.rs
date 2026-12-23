//! Generators shared by the property tests.

use proptest::prelude::*;

/// One arbitrary config line: mostly plausible, sometimes garbage.
pub(super) fn line_strategy() -> impl Strategy<Value = String> {
    prop_oneof![
        Just(String::new()),
        Just("# comment".to_owned()),
        "[ \t]{0,3}(Host|Match|User|Port|HostName|IdentityFile|LocalForward|Include) ?=? ?[a-z0-9*?!\"' \\\\#.]{0,12}",
        "[ -~\t]{0,16}",
    ]
}
