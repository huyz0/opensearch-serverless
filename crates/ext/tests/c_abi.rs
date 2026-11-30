//! The C ABI types (docs/specs/plugin-system, slice 5): their layout is what a
//! plugin built in another language sees, and the table is judged by size
//! and version before any field past them is read.

use std::mem::{align_of, offset_of, size_of};

use oss_ext::c_abi::{
    HOST_TABLE_SIZE_1_0, OssBuf, OssHost, OssSlice, SYMBOL_ABI, SYMBOL_CALL, SYMBOL_INIT,
    SYMBOL_MANIFEST, SYMBOL_SHUTDOWN, TableError, table_accepted,
};
use oss_ext::{ABI_VERSION, VersionError, pack_abi};

const WORD: usize = size_of::<usize>();

#[test]
fn a_slice_and_a_buffer_are_laid_out_as_c_would() {
    assert_eq!(
        (offset_of!(OssSlice, ptr), offset_of!(OssSlice, len)),
        (0, WORD)
    );
    assert_eq!(size_of::<OssSlice>(), WORD.saturating_mul(2));
    assert_eq!(
        (
            offset_of!(OssBuf, ptr),
            offset_of!(OssBuf, cap),
            offset_of!(OssBuf, len)
        ),
        (0, WORD, WORD.saturating_mul(2))
    );
    assert_eq!(size_of::<OssBuf>(), WORD.saturating_mul(3));
    assert_eq!(align_of::<OssBuf>(), WORD);
}

#[test]
fn the_host_table_starts_with_its_size_and_version_and_only_grows_at_the_end() {
    assert_eq!(offset_of!(OssHost, size), 0);
    assert_eq!(offset_of!(OssHost, version), WORD);
    let after_version = offset_of!(OssHost, ctx);
    assert!(after_version >= WORD.saturating_add(size_of::<u32>()));
    // The order of the 1.0 fields is the contract: reordering one breaks every plugin built so far.
    let order = [
        offset_of!(OssHost, ctx),
        offset_of!(OssHost, call),
        offset_of!(OssHost, alloc),
        offset_of!(OssHost, free),
    ];
    assert!(
        order.windows(2).all(|w| w[0].saturating_add(WORD) == w[1]),
        "{order:?}"
    );
    assert_eq!(HOST_TABLE_SIZE_1_0, size_of::<OssHost>());
    assert_eq!(HOST_TABLE_SIZE_1_0, order[3].saturating_add(WORD));
}

#[test]
fn a_table_is_judged_by_its_size_before_its_version_and_both_before_use() {
    assert_eq!(
        table_accepted(HOST_TABLE_SIZE_1_0, ABI_VERSION, HOST_TABLE_SIZE_1_0),
        Ok(())
    );
    // A newer host's larger table is fine for a plugin that needs only 1.0.
    assert_eq!(
        table_accepted(
            HOST_TABLE_SIZE_1_0.saturating_add(8),
            ABI_VERSION,
            HOST_TABLE_SIZE_1_0
        ),
        Ok(())
    );
    assert_eq!(
        table_accepted(
            HOST_TABLE_SIZE_1_0.saturating_sub(1),
            ABI_VERSION,
            HOST_TABLE_SIZE_1_0
        ),
        Err(TableError::TooSmall {
            size: HOST_TABLE_SIZE_1_0.saturating_sub(1),
            needed: HOST_TABLE_SIZE_1_0
        })
    );
    // A plugin that wants a field the host does not have refuses to start.
    assert!(
        table_accepted(
            HOST_TABLE_SIZE_1_0,
            ABI_VERSION,
            HOST_TABLE_SIZE_1_0.saturating_add(1)
        )
        .is_err()
    );
    let (major, minor) = oss_ext::unpack_abi(ABI_VERSION);
    assert_eq!(
        table_accepted(
            HOST_TABLE_SIZE_1_0,
            pack_abi(major.saturating_add(1), 0),
            HOST_TABLE_SIZE_1_0
        ),
        Err(TableError::Version(VersionError::OtherMajor {
            module: major.saturating_add(1),
            host: major
        }))
    );
    assert!(
        table_accepted(
            HOST_TABLE_SIZE_1_0,
            pack_abi(major, minor.saturating_add(1)),
            HOST_TABLE_SIZE_1_0
        )
        .is_err()
    );
}

#[test]
fn the_symbols_are_the_names_the_adr_gives() {
    assert_eq!(
        [
            SYMBOL_ABI,
            SYMBOL_MANIFEST,
            SYMBOL_INIT,
            SYMBOL_CALL,
            SYMBOL_SHUTDOWN
        ],
        [
            "oss_plugin_abi",
            "oss_plugin_manifest",
            "oss_plugin_init",
            "oss_plugin_call",
            "oss_plugin_shutdown"
        ]
    );
}
