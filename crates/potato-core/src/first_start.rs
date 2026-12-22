//! Skips Apple's setup: a helper makes a user the first time macOS starts.
//!
//! The scripts that install and wipe macOS put the helper on its disk. It runs
//! once, before anybody logs in, and removes itself. When it fails, it leaves
//! Apple's setup as it is, so nobody is locked out.

use std::{fs, path::Path};

use anyhow::Result;

/// The full name of the user. The account name has small letters.
pub const USER: &str = "PotatoVM";
/// macOS refuses to log in by itself without a password.
pub const PASSWORD: &str = "potato";

/// Names on the script disk.
const HELPER: &str = "setup.sh";
const SERVICE: &str = "setup.pls";

/// Puts the helper next to the script for the recovery system, or removes an
/// old one from there.
pub fn write(folder: &Path, on: bool) -> Result<()> {
    for (name, text) in [(HELPER, HELPER_SCRIPT), (SERVICE, SERVICE_FILE)] {
        let path = folder.join(name);
        if on {
            fs::write(path, text)?;
        } else if path.exists() {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}

/// Shell commands that copy the helper to the volume in `$data`.
pub const COPY: &str = r#"if [ -f "${0%/*}/setup.sh" ]; then
    mkdir -p "$data/Library/LaunchDaemons" "$data/private/var/db"
    cp "${0%/*}/setup.sh" "$data/private/var/db/potato-setup.sh"
    cp "${0%/*}/setup.pls" "$data/Library/LaunchDaemons/potato.setup.plist"
    for file in "$data/private/var/db/potato-setup.sh" "$data/Library/LaunchDaemons/potato.setup.plist"; do
        chown 0:0 "$file"
        chmod 644 "$file"
        xattr -c "$file" 2>/dev/null
    done
fi
"#;

const SERVICE_FILE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>potato.setup</string>
    <key>ProgramArguments</key>
    <array>
        <string>/bin/sh</string>
        <string>/private/var/db/potato-setup.sh</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>StandardOutPath</key>
    <string>/private/var/log/potato-setup.log</string>
    <key>StandardErrorPath</key>
    <string>/private/var/log/potato-setup.log</string>
</dict>
</plist>
"#;

const HELPER_SCRIPT: &str = r#"#!/bin/sh
# Made by Potato VM. Makes a user the first time macOS starts, then removes itself.
name=PotatoVM
user=potatovm
password=potato
done=/private/var/db/.AppleSetupDone
remove() {
    rm -f /Library/LaunchDaemons/potato.setup.plist /private/var/db/potato-setup.sh
}

# Without a user, nobody could log in, so this brings back Apple's setup.
give_up() {
    rm -f "$done"
    remove
    sync
    shutdown -r now
    exit 1
}

# This comes first: Apple's setup starts within seconds, and once it did, it
# goes on after the restart.
touch "$done"
chown 0:0 "$done"

# The user database needs a moment.
tries=0
until dscl . -read /Users/root UniqueID >/dev/null 2>&1; do
    tries=$((tries + 1))
    [ $tries -gt 60 ] && give_up
    sleep 1
done
# Somebody has an account, so there is nothing to do.
if dscl . -list /Users UniqueID | awk '$2 > 500 { found = 1 } END { exit !found }'; then
    remove
    exit 0
fi

sysadminctl -addUser $user -fullName "$name" -password $password -admin
if ! dscl . -read /Users/$user UniqueID >/dev/null 2>&1; then
    give_up
fi
[ -d /Users/$user ] || createhomedir -c -u $user

# sysadminctl cannot do this without somebody who is an administrator already.
dseditgroup -o edit -a $user -t user admin
# macOS remembers who is in a group, even after a restart.
dsmemberutil flushcache

# Log in without a question. sysadminctl needs somebody who is logged in, so
# this writes the file itself: the password, hidden the way macOS does it.
printf '\015\346\046\102\246\323\335\352\243\271\037\175' > /etc/kcpassword
chown 0:0 /etc/kcpassword
chmod 600 /etc/kcpassword
defaults write /Library/Preferences/com.apple.loginwindow autoLoginUser $user

# The picture of the user is Apple's potato emoji.
picture=/private/var/db/potato-user.png
osascript -l JavaScript - "$picture" <<'JS'
ObjC.import("AppKit");
function run(files) {
    const size = 512;
    const image = $.NSBitmapImageRep.alloc.initWithBitmapDataPlanesPixelsWidePixelsHighBitsPerSampleSamplesPerPixelHasAlphaIsPlanarColorSpaceNameBytesPerRowBitsPerPixel(
        null, size, size, 8, 4, true, false, $.NSDeviceRGBColorSpace, 0, 0);
    $.NSGraphicsContext.setCurrentContext($.NSGraphicsContext.graphicsContextWithBitmapImageRep(image));
    $.NSColor.colorWithSRGBRedGreenBlueAlpha(1, 0.86, 0.55, 1).set;
    $.NSRectFill($.NSMakeRect(0, 0, size, size));
    const style = $.NSMutableDictionary.alloc.init;
    style.setObjectForKey($.NSFont.systemFontOfSize(330), $("NSFont"));
    const potato = $("\uD83E\uDD54");
    const area = potato.sizeWithAttributes(style);
    potato.drawAtPointWithAttributes(
        $.NSMakePoint((size - area.width) / 2, (size - area.height) / 2), style);
    const png = 4;
    image.representationUsingTypeProperties(png, $.NSDictionary.dictionary)
        .writeToFileAtomically(files[0], true);
}
JS
if [ -s "$picture" ]; then
    dscl . -delete /Users/$user JPEGPhoto 2>/dev/null
    dscl . -delete /Users/$user Picture 2>/dev/null
    fields='dsRecTypeStandard:Users 2 dsAttrTypeStandard:RecordName externalbinary:dsAttrTypeStandard:JPEGPhoto'
    printf '0x0A 0x5C 0x3A 0x2C %s\n%s:%s\n' "$fields" $user "$picture" > "$picture.import"
    dsimport "$picture.import" /Local/Default M
    rm -f "$picture" "$picture.import"
fi

# QEMU's keyboard, so macOS does not ask what kind it is.
defaults write /Library/Preferences/com.apple.keyboardtype keyboardtype -dict-add 1-1575-0 -int 40

# The questions after the first login: accounts, Siri, privacy and so on.
version=$(sw_vers -productVersion)
build=$(sw_vers -buildVersion)
seen=/Users/$user/Library/Preferences/com.apple.SetupAssistant
mkdir -p /Users/$user/Library/Preferences
for question in AccessibilityFeatures ActivationLock AgeRange AppStore Appearance AppearanceSetup \
    ApplePaySetup AvatarSetup CloudSetup Intelligence LockdownMode Privacy ScreenTime SiriSetup \
    SyncSetup SyncSetup2 TermsOfAddress TouchIDSetup TrueTone Welcome; do
    defaults write "$seen" "DidSee$question" -bool true
done
defaults write "$seen" LastSeenCloudProductVersion "$version"
defaults write "$seen" LastSeenDiagnosticsProductVersion "$version"
defaults write "$seen" LastSeenSiriProductVersion "$version"
defaults write "$seen" LastSeenIntelligenceProductVersion "$version"
defaults write "$seen" LastSeenBuddyBuildVersion "$build"
defaults write "$seen" LastPreLoginTasksPerformedVersion "$version"
defaults write "$seen" LastPreLoginTasksPerformedBuild "$build"
defaults write "$seen" MiniBuddyLaunch -bool false
chown -R $user:staff /Users/$user/Library/Preferences

dsmemberutil flushcache
remove
sync
shutdown -r now
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_and_removes_the_helper() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), true).unwrap();
        for name in [HELPER, SERVICE] {
            assert!(COPY.contains(name));
            let text = fs::read_to_string(dir.path().join(name)).unwrap();
            assert!(!text.contains('\r'));
        }
        plist::Value::from_file(dir.path().join(SERVICE)).unwrap();
        assert!(HELPER_SCRIPT.contains(&format!("name={USER}\n")));
        assert!(HELPER_SCRIPT.contains(&format!("password={PASSWORD}\n")));
        write(dir.path(), false).unwrap();
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn the_hidden_password_is_the_password() {
        const KEY: [u8; 11] = [
            0x7d, 0x89, 0x52, 0x23, 0xd2, 0xbc, 0xdd, 0xea, 0xa3, 0xb9, 0x1f,
        ];
        let mut hidden = String::new();
        for index in 0..12 {
            let letter = PASSWORD.as_bytes().get(index).unwrap_or(&0);
            hidden += &format!("\\{:03o}", letter ^ KEY[index % KEY.len()]);
        }
        assert!(HELPER_SCRIPT.contains(&format!("printf '{hidden}' > /etc/kcpassword")));
    }

    #[test]
    fn without_a_user_setup_comes_back() {
        let check = HELPER_SCRIPT
            .find("if ! dscl . -read /Users/$user")
            .unwrap();
        let after = &HELPER_SCRIPT[check..];
        assert!(after.lines().nth(1).unwrap().contains("give_up"));
        assert!(HELPER_SCRIPT.contains("give_up() {\n    rm -f \"$done\"\n"));
    }
}
