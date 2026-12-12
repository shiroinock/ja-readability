# ja-readability. `cargo test --workspace` runs in checkPhase, so building this also runs the tests.
{
  lib,
  stdenv,
  rustPlatform,
  pkg-config,
  makeWrapper,
  wayland,
  libxkbcommon,
  libxcb,
  libx11,
  vulkan-loader,
  fontconfig,
  freetype,
  fonts,
}:
let
  linuxLibs = [
    wayland
    libxkbcommon
    libxcb
    libx11
    vulkan-loader
    fontconfig
    freetype
  ];
in
rustPlatform.buildRustPackage {
  pname = "ja-readability";
  version = "0.1.0";
  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./crates
      ./plugin
      ./schemas
    ];
  };
  cargoLock = {
    lockFile = ./Cargo.lock;
    outputHashes."lievre-gpui-0.0.0" = "sha256-qa2ZJ9TluZOCeWvxw8ebweqOeiP5w877aVKyXbTKNKM=";
  };
  cargoBuildFlags = [ "--workspace" ];
  cargoTestFlags = [ "--workspace" ];
  # GPUI が配置試験のセレクターを記録するには debug assertions が要る。
  checkType = "debug";
  nativeBuildInputs = [
    pkg-config
    makeWrapper
  ]
  ++ lib.optionals stdenv.hostPlatform.isLinux [ rustPlatform.bindgenHook ];
  buildInputs = lib.optionals stdenv.hostPlatform.isLinux linuxLibs;
  # jr は `claude` を起こす段(直し案)で、ユーザーの `claude` を PATH から探す。nixpkgs の
  # claude-code は wrapper に入れない(版が transcript の形とずれるため)。
  # plugin/ は、Claude Code のプラグインとして使えるように、store の share にも置く。
  postInstall = ''
    mkdir -p $out/share/ja-readability
    cp -r plugin $out/share/ja-readability/plugin
  '';
  postFixup = ''
    wrapProgram $out/bin/jr \
      --set-default LIEVRE_FONT_DIR ${fonts} \
      ${lib.optionalString stdenv.hostPlatform.isLinux "--suffix LD_LIBRARY_PATH : ${lib.makeLibraryPath linuxLibs}"}
  '';
  meta = {
    description = "読みづらかった Claude の応答を指摘として溜め、書き方のルールを育てる";
    homepage = "https://github.com/shiroinock/ja-readability";
    mainProgram = "jr";
    platforms = [
      "aarch64-darwin"
      "x86_64-linux"
      "aarch64-linux"
    ];
  };
}
