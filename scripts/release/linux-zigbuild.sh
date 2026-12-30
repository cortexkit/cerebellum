# Use the fleet's pinned Linux linker toolchain for reproducible glibc compatibility.
install_release_zigbuild() {
  local tool_dir=$1 rust_host=$2 mode=${3:-build} zig_sha256 zigbuild_sha256
  local zig_version=0.15.2 zigbuild_version=0.25.1
  case "$mode" in
    build | --zig-only) ;;
    *) printf 'error: unknown Linux release toolchain mode: %s\n' "$mode" >&2; return 1 ;;
  esac
  case "$rust_host" in
    x86_64-unknown-linux-gnu)
      zig_sha256=02aa270f183da276e5b5920b1dac44a63f1a49e55050ebde3aecc9eb82f93239
      zigbuild_sha256=58b40e7992d49d967f0f024577d608524ef10dc125ea6edc5aa9ab5828c80ecd ;;
    aarch64-unknown-linux-gnu)
      zig_sha256=958ed7d1e00d0ea76590d27666efbf7a932281b3d7ba0c6b01b0ff26498f667f
      zigbuild_sha256=87ebabb438bd71cc31c1a8602dd9e1d7c227f84aa120f85d57b3477d3bab9c38 ;;
    *) printf 'error: no pinned Linux release toolchain for %s\n' "$rust_host" >&2; return 1 ;;
  esac

  local zig="zig-${rust_host%%-*}-linux-$zig_version" zigbuild="cargo-zigbuild-$rust_host"
  (
    cd "$tool_dir" || exit 1
    curl --fail --silent --show-error --location --retry 3 -o "$zig.tar.xz" \
      "https://ziglang.org/download/$zig_version/$zig.tar.xz" || exit 1
    printf '%s  %s\n' "$zig_sha256" "$zig.tar.xz" | sha256sum --check || exit 1
    tar -xJf "$zig.tar.xz" || exit 1
    # Notices need Zig and its license files, not the Cargo subcommand.
    if [[ "$mode" == --zig-only ]]; then
      exit 0
    fi
    curl --fail --silent --show-error --location --retry 3 -o "$zigbuild.tar.xz" \
      "https://github.com/rust-cross/cargo-zigbuild/releases/download/v$zigbuild_version/$zigbuild.tar.xz" || exit 1
    printf '%s  %s\n' "$zigbuild_sha256" "$zigbuild.tar.xz" | sha256sum --check || exit 1
    tar -xJf "$zigbuild.tar.xz"
  ) || return 1
  if [[ "$mode" == build ]]; then
    export PATH="$tool_dir/$zig:$tool_dir/$zigbuild:$PATH"
  else
    export PATH="$tool_dir/$zig:$PATH"
  fi
}
