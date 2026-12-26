# What the round in Firefox needs (check/firefox.sh), all from nixpkgs, as shell.nix has the
# Chromium of the other checks. Playwright comes with the browsers of its own version. In web/:
#
#   nix-shell check/firefox.nix --run 'check/firefox.sh dist 6167'
{ pkgs ? import <nixpkgs> { } }:
pkgs.mkShell {
  nativeBuildInputs = with pkgs; [
    nodejs
    ffmpeg-headless
    # Real key presses, through a window system: a screen that nobody sees.
    xvfb
    xdotool
    setxkbmap
    xkbcomp
    # A sound server whose loudspeaker is nowhere.
    pulseaudio
    # Pictures of the whole screen, for --shots.
    imagemagick
  ];
  PLAYWRIGHT = pkgs.playwright-driver;
  PLAYWRIGHT_BROWSERS_PATH = pkgs.playwright-driver.browsers;
  PLAYWRIGHT_SKIP_VALIDATE_HOST_REQUIREMENTS = "true";
  # Playwright's Chromium has no input method, so no dead keys: real keys are pressed in this one.
  CHROMIUM = "${pkgs.chromium}/bin/chromium";
  # Playwright's Firefox finds neither ffmpeg (H.264, AAC) nor the sound server by itself.
  FIREFOX_LIBS = pkgs.lib.makeLibraryPath [ pkgs.ffmpeg-headless pkgs.libpulseaudio ];
  # Firefox has emoji of its own. Chromium takes the machine's, and the app offers none that cannot be drawn.
  CHROMIUM_FONTS = pkgs.makeFontsConf {
    fontDirectories = [ pkgs.dejavu_fonts pkgs.noto-fonts-color-emoji ];
  };
}
