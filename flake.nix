{
  description = "ja-readability: 読みづらかった Claude の応答を指摘として溜め、書き方のルールを育てる";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    flake-utils.url = "github:numtide/flake-utils";
    lievre = {
      url = "github:shiroinock/lievre/92fa117929b14ee9da2357f33fc9d9738302d5b5";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      flake-utils,
      lievre,
    }:
    flake-utils.lib.eachSystem [ "aarch64-darwin" "x86_64-linux" "aarch64-linux" ] (
      system:
      let
        pkgs = nixpkgs.legacyPackages.${system};
        inherit (pkgs) lib;
        fonts = lievre.packages.${system}.gpui.fonts;
        ja-readability = pkgs.callPackage ./package.nix { inherit fonts; };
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
          LIEVRE_FONT_DIR = fonts;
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
