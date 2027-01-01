#pragma once

#include <cstdint>
#include <mutex>

namespace nosvibebot::game {

/// Controls Direct3D 9 rendering suppression ("No Render") and optional FPS capping
/// for background game clients. Hooks are installed lazily on first activation and
/// survive game patches (they target standard `d3d9.dll` COM vtable slots).
class RenderControl final {
public:
    /// Enables or disables No Render and sets an optional FPS cap (0 = uncapped).
    void set(bool no_render, std::uint16_t fps_cap);

    /// Restores normal rendering and removes any FPS cap (called on disconnect).
    void reset();

private:
    void ensure_hooks_installed();

    std::mutex mutex_;
    bool installed_ = false;
};

}  // namespace nosvibebot::game