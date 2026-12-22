//! The helper in macOS. It opens the shared folder in Finder and passes the
//! clipboard on. The switches are on the Windows side, so the helper only asks
//! for them, and changing it does not get software in macOS any further.

use std::{fs, path::Path};

use anyhow::Result;

/// Names on the script disk.
const HELPER: &str = "share.sh";
const SERVICE: &str = "share.pls";

const HELPER_PATH: &str = "/Library/Application Support/PotatoVM/share.sh";
const SERVICE_PATH: &str = "/Library/LaunchDaemons/potato.sharing.plist";

/// Puts the helper next to the script for the recovery system.
pub fn write(folder: &Path, port: u16) -> Result<()> {
    fs::write(folder.join(HELPER), helper(port))?;
    fs::write(folder.join(SERVICE), SERVICE_FILE)?;
    Ok(())
}

/// Shell commands that copy the helper to the volume in `$data`.
pub const COPY: &str = r#"helper="$data/Library/Application Support/PotatoVM"
service="$data/Library/LaunchDaemons/potato.sharing.plist"
mkdir -p "$helper" "$data/Library/LaunchDaemons"
cp "${0%/*}/share.sh" "$helper/share.sh"
cp "${0%/*}/share.pls" "$service"
chown 0:0 "$helper" "$helper/share.sh" "$service"
chmod 755 "$helper"
chmod 644 "$helper/share.sh" "$service"
xattr -c "$helper/share.sh" "$service" 2>/dev/null
"#;

/// A script for a macOS without the helper. It asks for an administrator in a
/// window, which also accepts an empty password, unlike `sudo`.
pub fn setup(port: u16) -> String {
    let helper = helper(port);
    format!(
        r#"# Installs the helper for the shared folder and the shared clipboard of Potato VM.
files=$(mktemp -d) || exit 1
cat > "$files/share.sh" <<'POTATO_END'
{helper}POTATO_END
cat > "$files/share.pls" <<'POTATO_END'
{SERVICE_FILE}POTATO_END
cat > "$files/install.sh" <<'POTATO_END'
set -e
launchctl bootout system/potato.sharing 2>/dev/null || true
mkdir -p "/Library/Application Support/PotatoVM"
cp "${{0%/*}}/share.sh" "{HELPER_PATH}"
cp "${{0%/*}}/share.pls" {SERVICE_PATH}
chown 0:0 "{HELPER_PATH}" {SERVICE_PATH}
chmod 644 "{HELPER_PATH}" {SERVICE_PATH}
launchctl bootstrap system {SERVICE_PATH}
POTATO_END
echo "macOS asks for your password in a window."
if osascript - "$files/install.sh" <<'POTATO_END'
on run arguments
    do shell script "/bin/sh " & quoted form of item 1 of arguments with administrator privileges
end run
POTATO_END
then echo "Potato VM can share now."
else echo "The helper is not installed."
fi
rm -rf "$files"
"#
    )
}

fn helper(port: u16) -> String {
    HELPER_SCRIPT.replace("@PORT@", &port.to_string())
}

const SERVICE_FILE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>potato.sharing</string>
    <key>ProgramArguments</key>
    <array>
        <string>/bin/sh</string>
        <string>/Library/Application Support/PotatoVM/share.sh</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
</dict>
</plist>
"#;

const HELPER_SCRIPT: &str = r#"#!/bin/sh
# Made by Potato VM. Opens the shared folder and passes the clipboard on, while
# they are turned on in Potato VM on the Windows side.
host=http://10.0.2.2:@PORT@
folder=/Volumes/PotatoVM
export PATH=/usr/bin:/bin:/usr/sbin:/sbin
export LC_ALL=en_US.UTF-8

# Second part, as the user who is logged in: the clipboard.
if [ "$1" = clipboard ]; then
    files=$(mktemp -d) || exit 1
    trap 'kill $(jobs -p) 2>/dev/null; rm -rf "$files"' EXIT
    trap 'exit 0' TERM INT HUP
    # From macOS to Windows. "Concealed" marks passwords. A file has its name as text.
    osascript -l JavaScript - "$host" "$files/out" <<'JS' &
ObjC.import("AppKit");
function run([host, file]) {
    const app = Application.currentApplication();
    app.includeStandardAdditions = true;
    const board = $.NSPasteboard.generalPasteboard;
    let seen = board.changeCount;
    while (true) {
        delay(0.4);
        if (board.changeCount === seen) continue;
        seen = board.changeCount;
        const types = (ObjC.deepUnwrap(board.types) || []).join(" ");
        if (/Concealed|Transient|file-url/.test(types)) continue;
        const text = board.stringForType("public.utf8-plain-text");
        if (text.isNil() || text.length === 0 || text.length > 1000000) continue;
        text.writeToFileAtomicallyEncodingError($(file), true, $.NSUTF8StringEncoding, null);
        try {
            app.doShellScript(`curl -s -m 5 -T '${file}' ${host}/clipboard; rm -f '${file}'`);
        } catch (error) {}
    }
}
JS
    sender=$!
    # From Windows to macOS. The server answers when there is something new.
    # This ends when the clipboard is turned off or somebody else logs in, and
    # the first part starts it again.
    version=0
    while kill -0 $sender 2>/dev/null && [ "$(stat -f %Su /dev/console)" = "$(id -un)" ]; do
        status=$(curl -s -m 30 -H "If-None-Match: $version" -D "$files/head" -o "$files/in" \
            -w '%{http_code}' $host/clipboard)
        case $status in
            200 | 204)
                version=$(tr -d '\r' < "$files/head" | awk 'tolower($1) == "etag:" { print $2 }')
                [ "$status" = 200 ] && pbcopy < "$files/in"
                rm -f "$files/in"
                ;;
            304) ;;
            *) break ;;
        esac
    done
    exit 0
fi

# First part, as the system.
helper=
failed=0
close_folder() {
    if mount | grep -q " on $folder "; then
        umount -f $folder
    fi
    [ -d $folder ] && rmdir $folder 2>/dev/null
}
trap 'close_folder; exit 0' TERM INT
while :; do
    state=$(curl -s -m 3 $host/state)
    if [ -z "$state" ]; then
        failed=$((failed + 1))
        # One missing answer can have many reasons.
        [ $failed -lt 2 ] && continue
    else
        failed=0
    fi
    user=$(stat -f %Su /dev/console)
    case $user in root | _* | loginwindow) user= ;; esac
    if [ "$user" != "$last_user" ]; then
        close_folder
        last_user=$user
    fi
    [ -n "$user" ] && id=$(id -u "$user")

    case "$user $state" in
        " "*) ;;
        *folder=1*)
            if ! mount | grep -q " on $folder "; then
                mkdir -p $folder
                chown "$user" $folder
                launchctl asuser "$id" sudo -u "$user" \
                    mount_webdav -S -v PotatoVM $host/folder/ $folder
            fi
            ;;
        *) close_folder ;;
    esac
    case "$user $state" in
        " "*) ;;
        *clipboard=1*)
            if [ -z "$helper" ] || ! kill -0 "$helper" 2>/dev/null; then
                launchctl asuser "$id" sudo -u "$user" /bin/sh "$0" clipboard &
                helper=$!
            fi
            ;;
    esac
    sleep 2
done
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_helper_gets_everywhere_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), 4458).unwrap();
        let script = setup(4458);
        for name in [HELPER, SERVICE] {
            let text = fs::read_to_string(dir.path().join(name)).unwrap();
            assert!(COPY.contains(name) && script.contains(&text));
            assert!(!text.contains('\r') && !text.contains('@'));
            assert!(!text.contains("POTATO_END"));
        }
        assert!(script.contains("host=http://10.0.2.2:4458\n"));
        assert!(SERVICE_FILE.contains(HELPER_PATH));
        assert!(COPY.contains("/Library/LaunchDaemons/potato.sharing.plist"));
        plist::Value::from_file(dir.path().join(SERVICE)).unwrap();
    }
}
