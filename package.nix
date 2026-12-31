# BlindRSS as a Nix package, for Sona Linux (sonalinux.com) and other NixOS systems.
# Try it with: nix-build -E 'with import <nixpkgs> { }; callPackage ./package.nix { }'
# When ship-shape's rev in Cargo.lock moves, its outputHashes line moves with it.
{ lib, rustPlatform, cmake, ninja, perl, go, git, pkg-config, gettext, makeWrapper
, wrapGAppsHook3, copyDesktopItems, makeDesktopItem, wxwidgets_3_3, gtk3, webkitgtk_4_1
, libsecret, libnotify, SDL2, libpng, libjpeg, libtiff, expat, libxkbcommon, libxtst, libGL, libGLU
, openssl, gst_all_1, libvlc, ffmpeg, yt-dlp, deno, xdg-utils }:

rustPlatform.buildRustPackage {
  pname = "blindrss";
  version = (lib.importTOML ./app/Cargo.toml).package.version;
  src = lib.cleanSource ./.;

  cargoLock = {
    lockFile = ./Cargo.lock;
    outputHashes."ship-shape-0.6.0" = "sha256-hir3VZo1nxgMi98ByyY9ig1+WQnWvF7MAeQcjipYDaA=";
  };
  cargoBuildFlags = [ "-p" "blindrss" ];
  # The release workflow runs the tests; some of them need the network.
  doCheck = false;

  nativeBuildInputs = [ cmake ninja perl go git pkg-config gettext rustPlatform.bindgenHook makeWrapper wrapGAppsHook3 copyDesktopItems ];
  # No gst-plugins-bad: with it wxWidgets wants libgstplayer.
  buildInputs = [ gtk3 webkitgtk_4_1 libsecret libnotify SDL2 libpng libjpeg libtiff expat libxkbcommon libxtst libGL libGLU openssl ]
    ++ (with gst_all_1; [ gstreamer gst-plugins-base gst-plugins-good gst-libav ]);
  dontUseCmakeConfigure = true;
  dontUseNinjaBuild = true;
  dontUseNinjaInstall = true;
  dontWrapGApps = true;

  # wxdragon-sys downloads wxWidgets unless it is given the source.
  preBuild = ''
    cp -r ${wxwidgets_3_3.src} "$NIX_BUILD_TOP/wxWidgets"
    chmod -R u+w "$NIX_BUILD_TOP/wxWidgets"
    export WXWIDGETS_DIR="$NIX_BUILD_TOP/wxWidgets"
    # nixpkgs asks for system libraries here; build the bundled ones, as releases do.
    unset LIBSQLITE3_SYS_USE_PKG_CONFIG
  '';

  # The app looks for its sounds and guides beside its executable.
  postInstall = ''
    mkdir -p $out/lib/blindrss/sounds $out/lib/blindrss/docs
    mv $out/bin/blindrss $out/lib/blindrss/blindrss
    cp app/assets/sounds/*.wav $out/lib/blindrss/sounds/
    cp -r docs/help $out/lib/blindrss/docs/
  '';

  desktopItems = [
    (makeDesktopItem {
      name = "blindrss";
      desktopName = "BlindRSS";
      comment = "RSS and podcast reader for screen reader users";
      exec = "blindrss";
      categories = [ "Network" "Feed" ];
    })
  ];

  # libVLC is opened at run time, so nothing else puts it on the library path.
  postFixup = ''
    patchelf --add-rpath ${lib.makeLibraryPath [ libvlc ]} $out/lib/blindrss/blindrss
    makeWrapper $out/lib/blindrss/blindrss $out/bin/blindrss \
      "''${gappsWrapperArgs[@]}" \
      --suffix PATH : ${lib.makeBinPath [ ffmpeg yt-dlp deno xdg-utils ]}
  '';

  meta = {
    description = "Accessible RSS and podcast reader for screen reader users";
    homepage = "https://github.com/serrebidev/BlindRSS-Rust";
    license = lib.licenses.mit;
    mainProgram = "blindrss";
    platforms = lib.platforms.linux;
  };
}
