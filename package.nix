# ja-readability. `cargo test --workspace` runs in checkPhase, so building this also runs the tests.
# 段 1 は CLI だけなので、gpui と lievre の依存は入れない(画面を作る段で足す)。
{
  lib,
  rustPlatform,
}:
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
  cargoLock.lockFile = ./Cargo.lock;
  cargoBuildFlags = [ "--workspace" ];
  cargoTestFlags = [ "--workspace" ];
  # jr は `claude` を起こす段(直し案)で、ユーザーの `claude` を PATH から探す。nixpkgs の
  # claude-code は wrapper に入れない(版が transcript の形とずれるため)。
  # plugin/ は、Claude Code のプラグインとして使えるように、store の share にも置く。
  postInstall = ''
    mkdir -p $out/share/ja-readability
    cp -r plugin $out/share/ja-readability/plugin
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
