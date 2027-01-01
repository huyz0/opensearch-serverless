//! Registry ids of the OpenSearch exceptions read or written in full
//! (`OpenSearchServerException`, `OpenSearchException`).

/// `OpenSearchSecurityException`.
pub const SECURITY: i32 = 4;
/// `TransportException`.
pub const TRANSPORT: i32 = 34;
/// `NotSerializableExceptionWrapper`.
pub const NOT_SERIALIZABLE: i32 = 62;
/// `ActionNotFoundTransportException`.
pub const ACTION_NOT_FOUND: i32 = 101;
/// `RemoteTransportException`.
pub const REMOTE_TRANSPORT: i32 = 103;
/// `OpenSearchStatusException`.
pub const STATUS: i32 = 145;
/// `RepositoryException` (82), `RepositoryMissingException` (107) and
/// `RepositoryVerificationException` (120): an optional repository
/// name of their own.
pub const REPOSITORY: [i32; 3] = [82, 107, 120];
/// Registry ids at 3.10.0 whose class reads and writes nothing beyond
/// `OpenSearchException`'s own fields (its `StreamInput` constructor,
/// and each superclass's up to `OpenSearchException`, is only
/// `super(in)`): a version conflict (52), a missing document (29), a
/// mapping parse failure (126), an index not found (16) and the like.
/// Read in full, and written with no fields of their own.
pub const NO_OWN_FIELDS: [i32; 97] = [
    0, 2, 3, 5, 6, 7, 9, 10, 11, 13, 14, 15, 16, 18, 19, 21, 25, 29, 31, 32, 33, 34, 35, 37, 38,
    43, 44, 48, 52, 53, 56, 63, 65, 67, 68, 70, 74, 75, 77, 81, 86, 90, 91, 92, 94, 98, 102, 104,
    105, 106, 109, 111, 112, 113, 115, 116, 117, 118, 121, 123, 125, 126, 128, 130, 131, 132, 135,
    136, 137, 140, 141, 142, 144, 146, 147, 150, 151, 152, 153, 154, 156, 157, 158, 159, 160, 161,
    164, 165, 167, 168, 169, 170, 172, 173, 174, 176, 178,
];
