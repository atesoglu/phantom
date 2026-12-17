#!/usr/bin/env bash
# Install Phantom's desktop entry and icon for the current user.
# This is a development helper; packaged builds ship the same files.
set -euo pipefail

app_id="dev.atesoglu.phantom"
script_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
root_dir="$(dirname -- "$script_dir")"
data_home="${XDG_DATA_HOME:-$HOME/.local/share}"
bin_dir="$HOME/.local/bin"
desktop_dir="$data_home/applications"
icon_dir="$data_home/icons/hicolor/scalable/apps"
source_desktop="$root_dir/data/$app_id.desktop"
source_icon="$root_dir/data/icons/hicolor/scalable/apps/$app_id.svg"

tmp=""
cleanup() {
	if [ -n "$tmp" ]; then
		rm -f "$tmp"
	fi
}
trap cleanup EXIT

refresh_caches() {
	if command -v update-desktop-database >/dev/null 2>&1; then
		update-desktop-database "$desktop_dir" >/dev/null 2>&1 || true
	fi
	if command -v gtk4-update-icon-cache >/dev/null 2>&1; then
		gtk4-update-icon-cache -f -t "$data_home/icons/hicolor" >/dev/null 2>&1 || true
	fi
}

built_binary() {
	if [ -x "$root_dir/target/release/phantom-ui" ]; then
		printf '%s\n' "$root_dir/target/release/phantom-ui"
	elif [ -x "$root_dir/target/debug/phantom-ui" ]; then
		printf '%s\n' "$root_dir/target/debug/phantom-ui"
	fi
}

install_files() {
	local binary escaped
	binary="$(built_binary)"

	if [ -n "$binary" ]; then
		# Point the development launcher at the built binary: ~/.local/bin is
		# not necessarily on the session PATH used by the shell.
		escaped="${binary//&/\\&}"
		escaped="${escaped//|/\\|}"
		tmp="$(mktemp)"
		sed "s|^Exec=.*|Exec=\"$escaped\"|" "$source_desktop" >"$tmp"
		install -Dm644 "$tmp" "$desktop_dir/$app_id.desktop"
		rm -f "$tmp"
		tmp=""
	else
		install -Dm644 "$source_desktop" "$desktop_dir/$app_id.desktop"
		echo "note: no built binary found; build first, then rerun for a working launcher"
	fi
	install -Dm644 "$source_icon" "$icon_dir/$app_id.svg"

	# Optional terminal convenience. Never overwrite a regular file or a
	# symlink that points outside this repository's target directory.
	if [ -n "$binary" ]; then
		if [ -L "$bin_dir/phantom-ui" ]; then
			local current
			current="$(readlink -f "$bin_dir/phantom-ui" 2>/dev/null || true)"
			case "$current" in
			"$root_dir"/target/*) ln -sfn "$binary" "$bin_dir/phantom-ui" ;;
			*) echo "note: leaving existing $bin_dir/phantom-ui alone" ;;
			esac
		elif [ -e "$bin_dir/phantom-ui" ]; then
			echo "note: leaving existing $bin_dir/phantom-ui alone"
		else
			mkdir -p "$bin_dir"
			ln -s "$binary" "$bin_dir/phantom-ui"
			echo "Linked $bin_dir/phantom-ui -> $binary"
		fi
	fi

	refresh_caches
	echo "Installed $app_id desktop entry and icon for $(id -un)."
	echo "Close and reopen Phantom if it is already running."
}

uninstall_files() {
	rm -f "$desktop_dir/$app_id.desktop" "$icon_dir/$app_id.svg"

	if [ -L "$bin_dir/phantom-ui" ]; then
		local target
		target="$(readlink -f "$bin_dir/phantom-ui" 2>/dev/null || true)"
		case "$target" in
		"$root_dir"/target/*)
			rm -f "$bin_dir/phantom-ui"
			echo "Removed $bin_dir/phantom-ui"
			;;
		esac
	fi

	refresh_caches
	echo "Removed $app_id desktop entry and icon."
}

case "${1:-install}" in
install) install_files ;;
uninstall) uninstall_files ;;
*)
	echo "usage: $0 [install|uninstall]" >&2
	exit 2
	;;
esac
