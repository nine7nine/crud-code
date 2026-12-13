# crud-cli's SDL configuration: CodeName's (~/Github/CodeName/third_party/sdl3-src/cmake, its notes/sdl-vendoring.md), copied.
#
# sdl3-sys configures this directory (sdl3_src::SOURCE_DIR) instead of SDL's own, and links what it
# installs. It builds third_party/SDL as a subproject with the options below, which override both
# SDL's defaults and the -D flags sdl3-sys passes. Re-check what we use with `grep -rn sdl3 src/`
# before changing anything here.
cmake_minimum_required(VERSION 3.16...4.4)
project(crud_cli_sdl LANGUAGES C)

macro(crud_sdl name value)
  set(${name} ${value} CACHE BOOL "crud-cli (third_party/sdl3-src/cmake)" FORCE)
endmacro()

# One static library, installed into sdl3-sys's OUT_DIR (sdl3.pc and SDL3Config.cmake are how it
# finds the library). As a subproject SDL defaults to installing nothing.
crud_sdl(SDL_SHARED OFF)
crud_sdl(SDL_STATIC ON)
crud_sdl(SDL_INSTALL ON)
crud_sdl(SDL_INSTALL_CPACK OFF)
crud_sdl(SDL_INSTALL_DOCS OFF)
crud_sdl(SDL_UNINSTALL OFF)
crud_sdl(SDL_TESTS OFF)
crud_sdl(SDL_TEST_LIBRARY OFF)
crud_sdl(SDL_EXAMPLES OFF)
set(SDL_VENDOR_INFO "crud-cli" CACHE STRING "" FORCE)

# Link what we use directly instead of dlopen()ing it at run time (the system libSDL3.so can dlopen
# ~30 libraries: X11 and its extensions, five audio stacks, Vulkan, udev, libusb...). EGL and the
# GL library are still loaded by SDL_GL_LoadLibrary, as everywhere.
crud_sdl(SDL_DEPS_SHARED OFF)

# What the GUI uses: video on Wayland, the GPU API on Vulkan (the GUI draws everything; OpenGL
# through EGL when Vulkan can't start or the settings ask for it), events, keyboard/text input,
# mouse, clipboard, hints. No audio, and no 2D renderer (SDL_RENDER).
crud_sdl(SDL_VIDEO ON)
crud_sdl(SDL_AUDIO OFF)
crud_sdl(SDL_CAMERA OFF)
crud_sdl(SDL_RENDER OFF)
crud_sdl(SDL_GPU ON)
crud_sdl(SDL_JOYSTICK OFF)
crud_sdl(SDL_HAPTIC OFF)
crud_sdl(SDL_HIDAPI OFF)
crud_sdl(SDL_SENSOR OFF)
crud_sdl(SDL_POWER OFF)
# The file chooser (SDL_ShowOpenFileDialog: attaching files to a prompt): the desktop's own, through
# the xdg portal (D-Bus, below), else zenity.
crud_sdl(SDL_DIALOG ON)
crud_sdl(SDL_TRAY OFF)

# Wayland only: no X11. No decorations from SDL (the GUI draws its own, as PatchBox), no KMS/DRM
# or GLES. Vulkan for the GPU API (libvulkan is loaded when a window asks for it, not linked).
crud_sdl(SDL_WAYLAND ON)
crud_sdl(SDL_WAYLAND_LIBDECOR OFF)
crud_sdl(SDL_X11 OFF)
crud_sdl(SDL_KMSDRM OFF)
crud_sdl(SDL_OFFSCREEN OFF)
crud_sdl(SDL_DUMMYVIDEO OFF)
crud_sdl(SDL_VULKAN ON)
crud_sdl(SDL_RENDER_VULKAN OFF)
crud_sdl(SDL_RENDER_GPU OFF)
crud_sdl(SDL_OPENGL ON)
crud_sdl(SDL_OPENGLES OFF)

# Platform glue. D-Bus on (2026-11-25; PatchBox has it off): only for the file chooser's portal.
# Otherwise unused: with the cursor-shape protocol (KWin, GNOME 46+) the compositor draws the
# cursors; input methods go through Wayland's text-input-v3; we let the screensaver be
# (SDL_VIDEO_ALLOW_SCREENSAVER) and use neither the colour-scheme portal nor SDL_OpenURL. No IBus, udev
# (joystick hotplug), io_uring (the async I/O API), libthai/fribidi (X11 message boxes), audio
# backends.
crud_sdl(SDL_DBUS ON)
crud_sdl(SDL_IBUS OFF)
crud_sdl(SDL_LIBUDEV OFF)
crud_sdl(SDL_LIBURING OFF)
crud_sdl(SDL_LIBTHAI OFF)
crud_sdl(SDL_FRIBIDI OFF)
crud_sdl(SDL_PIPEWIRE OFF)
crud_sdl(SDL_PULSEAUDIO OFF)
crud_sdl(SDL_ALSA OFF)
crud_sdl(SDL_JACK OFF)
crud_sdl(SDL_SNDIO OFF)
crud_sdl(SDL_OSS OFF)

# A section per function and per datum: the linker drops what the GUI never calls (blitters,
# image loading, YUV, the render API's core…) instead of whole files.
string(APPEND CMAKE_C_FLAGS " -ffunction-sections -fdata-sections")

add_subdirectory("${CMAKE_CURRENT_LIST_DIR}/../../SDL" sdl)
