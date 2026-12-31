//! The device and inode pair that names one file system object.

/// The identity of one opened object, which a replacement changes.
use cap_std::fs as cap_fs;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct MetadataIdentity {
    device: u64,
    inode: u64,
}

/// Reads the identity from metadata of an opened object.
pub(crate) fn metadata_identity(metadata: &cap_fs::Metadata) -> MetadataIdentity {
    use cap_std::fs::MetadataExt as _;

    MetadataIdentity {
        device: metadata.dev(),
        inode: metadata.ino(),
    }
}
