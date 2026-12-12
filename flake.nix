{
  description = "NixCtrl - Calm, minimalist NixOS generation & storage control center with Time Vault, diffs, GC roots explorer, automation, and MCP server";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs = { self, nixpkgs }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f system nixpkgs.legacyPackages.${system});
    in
    {
      packages = forAllSystems (system: pkgs:
        let
          pkg = pkgs.rustPlatform.buildRustPackage {
            pname = "nixctrl";
            version = "0.2.2";
            src = ./.;
            cargoLock.lockFile = ./Cargo.lock;

            nativeBuildInputs = with pkgs; [
              pkg-config
              wrapGAppsHook3
            ];

            buildInputs = with pkgs; [
              gtk3
              webkitgtk_4_1
              libsoup_3
              glib
              glib-networking
              openssl
            ];

            postInstall = ''
              install -Dm644 assets/nixctrl.desktop $out/share/applications/nixctrl.desktop
              substituteInPlace $out/share/applications/nixctrl.desktop \
                --replace-fail "Exec=nixctrl" "Exec=$out/bin/nixctrl"
              install -Dm644 assets/nixctrl.svg $out/share/icons/hicolor/scalable/apps/nixctrl.svg
            '';

            preFixup = ''
              gappsWrapperArgs+=(
                --set-default WEBKIT_DISABLE_DMABUF_RENDERER 1
              )
            '';

            meta = with pkgs.lib; {
              description = "Minimalist NixOS & Nix generation manager with Time Vault, storage analytics, diffs, automation, and MCP server";
              license = licenses.mit;
              platforms = platforms.linux;
              mainProgram = "nixctrl";
            };
          };
        in
        {
          default = pkg;
          nixctrl = pkg;
        });

      apps = forAllSystems (system: _pkgs: {
        default = {
          type = "app";
          program = "${self.packages.${system}.default}/bin/nixctrl";
        };
      });

      nixosModules.default = { config, lib, pkgs, ... }:
        let
          cfg = config.programs.nixctrl;
        in
        {
          options.programs.nixctrl.enable = lib.mkEnableOption "NixCtrl NixOS generation & storage control center";
          config = lib.mkIf cfg.enable {
            security.polkit.enable = lib.mkDefault true;
            environment.systemPackages = [
              self.packages.${pkgs.stdenv.hostPlatform.system}.default
            ];
          };
        };

      homeManagerModules.default = { config, lib, pkgs, ... }:
        let
          cfg = config.programs.nixctrl;
        in
        {
          options.programs.nixctrl.enable = lib.mkEnableOption "NixCtrl NixOS generation & storage control center";
          config = lib.mkIf cfg.enable {
            home.packages = [
              self.packages.${pkgs.stdenv.hostPlatform.system}.default
            ];
          };
        };
    };
}
