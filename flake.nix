{
  description = "ja-readability: 読みづらかった Claude の応答を指摘として溜め、書き方のルールを育てる";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    flake-utils.url = "github:numtide/flake-utils";
  };

  outputs =
    {
      self,
      nixpkgs,
      flake-utils,
    }:
    flake-utils.lib.eachSystem [ "aarch64-darwin" "x86_64-linux" "aarch64-linux" ] (
      system:
      let
        pkgs = nixpkgs.legacyPackages.${system};
        inherit (pkgs) lib;
        ja-readability = pkgs.callPackage ./package.nix { };
      in
      {
        packages.default = ja-readability;
        apps.default = {
          type = "app";
          program = lib.getExe ja-readability;
          meta.description = "読みづらかった応答を ja-readability に送る(jr)";
        };
        checks.default = ja-readability;
        devShells.default = pkgs.mkShell {
          inputsFrom = [ ja-readability ];
          packages = with pkgs; [
            cargo
            rustc
            rustfmt
            clippy
            rust-analyzer
            git
            gh
            nixfmt
          ];
        };
        formatter = pkgs.nixfmt-tree;
      }
    );
}
