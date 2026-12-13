// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! rust_only: `getPolicySetting` against the real registry, under a vendor
//! of its own: the user policy first, then the machine one (written only
//! when the test may, as an administrator), with the value types
//! `QSettings` reads.

#![cfg(windows)]

use nc_platform::policies::{PolicyValue, read_policy};
use windows_registry::{CURRENT_USER, LOCAL_MACHINE};

const VENDOR: &str = "NcrsPolicyTest";
const APP: &str = "Nextcloud";
const VENDOR_KEY: &str = r"Software\Policies\NcrsPolicyTest";

#[test]
fn rust_only_policies_registry() {
    let user = CURRENT_USER.create(format!(r"{VENDOR_KEY}\{APP}")).unwrap();
    user.set_u32("confirmExternalStorage", 0).unwrap();
    user.set_string("newBigFolderSizeLimit", "250").unwrap();
    user.set_u64("big", 1 << 40).unwrap();
    assert_eq!(
        read_policy(VENDOR, APP, "confirmExternalStorage"),
        Some(PolicyValue::Int(0))
    );
    assert_eq!(
        read_policy(VENDOR, APP, "newBigFolderSizeLimit").map(|v| v.to_i64()),
        Some(250)
    );
    assert_eq!(
        read_policy(VENDOR, APP, "big"),
        Some(PolicyValue::Int(1 << 40))
    );
    assert_eq!(read_policy(VENDOR, APP, "useNewBigFolderSizeLimit"), None);
    assert_eq!(read_policy(VENDOR, "Other", "confirmExternalStorage"), None);

    // The machine policy, below the user's.
    if let Ok(machine) = LOCAL_MACHINE.create(format!(r"{VENDOR_KEY}\{APP}")) {
        machine.set_u32("confirmExternalStorage", 1).unwrap();
        machine.set_u32("useNewBigFolderSizeLimit", 0).unwrap();
        assert_eq!(
            read_policy(VENDOR, APP, "confirmExternalStorage"),
            Some(PolicyValue::Int(0))
        );
        assert_eq!(
            read_policy(VENDOR, APP, "useNewBigFolderSizeLimit"),
            Some(PolicyValue::Int(0))
        );
        LOCAL_MACHINE.remove_tree(VENDOR_KEY).unwrap();
        eprintln!("machine policy checked");
    } else {
        eprintln!("machine policy not writable: skipped");
    }
    CURRENT_USER.remove_tree(VENDOR_KEY).unwrap();
    assert_eq!(read_policy(VENDOR, APP, "confirmExternalStorage"), None);
}
