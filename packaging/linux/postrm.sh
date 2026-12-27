#!/bin/sh
# Debian post-removal maintainer script for Sambler.
# Cleans up optional Wayland udev/uinput permissions on package remove or purge.

set -eu

GROUP_NAME="sambler-input"

cleanup_wayland_permissions() {
  had_sambler_setup=0

  if [ -e /etc/udev/rules.d/99-sambler-input.rules ]; then
    had_sambler_setup=1
    rm -f /etc/udev/rules.d/99-sambler-input.rules
  fi

  if [ -e /etc/modules-load.d/sambler-uinput.conf ]; then
    had_sambler_setup=1
    rm -f /etc/modules-load.d/sambler-uinput.conf
  fi

  if command -v getent >/dev/null 2>&1; then
    group_entry="$(getent group "$GROUP_NAME" 2>/dev/null | head -n 1 || true)"
    if [ -n "$group_entry" ]; then
      had_sambler_setup=1
      group_members="$(printf '%s\n' "$group_entry" | cut -d: -f4)"
      if [ -n "$group_members" ] && command -v gpasswd >/dev/null 2>&1; then
        old_ifs="$IFS"
        IFS=','
        set -f
        for member in $group_members; do
          if [ -n "$member" ]; then
            gpasswd -d "$member" "$GROUP_NAME" >/dev/null 2>&1 || true
          fi
        done
        set +f
        IFS="$old_ifs"
      fi
      if command -v setfacl >/dev/null 2>&1; then
        for dev in /dev/input/event*; do
          if [ -e "$dev" ]; then
            setfacl -x "g:${GROUP_NAME}" "$dev" >/dev/null 2>&1 || true
          fi
        done
      fi
      if command -v groupdel >/dev/null 2>&1; then
        groupdel "$GROUP_NAME" >/dev/null 2>&1 || true
      fi
    fi
  fi

  # Only touch /dev/uinput and reload udev if Sambler's Wayland opt-in was
  # actually configured on this system (never clobber other tools like ydotoold,
  # Steam, or Sunshine).
  if [ "$had_sambler_setup" -eq 1 ]; then
    if [ -e /dev/uinput ]; then
      chown root:root /dev/uinput >/dev/null 2>&1 || true
      chmod 0600 /dev/uinput >/dev/null 2>&1 || true
    fi

    if command -v udevadm >/dev/null 2>&1; then
      udevadm control --reload-rules >/dev/null 2>&1 || true
      udevadm trigger --subsystem-match=misc --subsystem-match=input >/dev/null 2>&1 || true
    fi
  fi
}

case "${1:-}" in
  remove|purge)
    cleanup_wayland_permissions
    ;;
  upgrade|failed-upgrade|abort-install|abort-upgrade|disappear)
    ;;
  *)
    ;;
esac

exit 0
