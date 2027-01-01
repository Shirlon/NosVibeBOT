#include "game/render.hpp"

#include <windows.h>
#include <d3d9.h>

#include <atomic>
#include <chrono>
#include <cstdint>
#include <string>

#include <MinHook.h>

#include "diag/log.hpp"
#include "error.hpp"

namespace nosvibebot::game {
namespace {

using Direct3DCreate9Fn = IDirect3D9*(WINAPI*)(UINT);
using PresentFn = HRESULT(STDMETHODCALLTYPE*)(IDirect3DDevice9*, const RECT*, const RECT*, HWND, const RGNDATA*);
using DrawPrimitiveFn = HRESULT(STDMETHODCALLTYPE*)(IDirect3DDevice9*, D3DPRIMITIVETYPE, UINT, UINT);
using DrawIndexedPrimitiveFn = HRESULT(STDMETHODCALLTYPE*)(IDirect3DDevice9*, D3DPRIMITIVETYPE, INT, UINT, UINT, UINT, UINT);
using DrawPrimitiveUPFn = HRESULT(STDMETHODCALLTYPE*)(IDirect3DDevice9*, D3DPRIMITIVETYPE, UINT, const void*, UINT);
using DrawIndexedPrimitiveUPFn =
    HRESULT(STDMETHODCALLTYPE*)(IDirect3DDevice9*, D3DPRIMITIVETYPE, UINT, UINT, UINT, const void*, D3DFORMAT, const void*, UINT);

constexpr D3DCOLOR kBlankColor = D3DCOLOR_XRGB(24, 28, 40);

std::atomic<bool> g_no_render{false};
std::atomic<std::uint16_t> g_fps_cap{0};

PresentFn g_present_original = nullptr;
DrawPrimitiveFn g_draw_primitive_original = nullptr;
DrawIndexedPrimitiveFn g_draw_indexed_primitive_original = nullptr;
DrawPrimitiveUPFn g_draw_primitive_up_original = nullptr;
DrawIndexedPrimitiveUPFn g_draw_indexed_primitive_up_original = nullptr;

std::chrono::steady_clock::time_point g_last_present{};

HRESULT STDMETHODCALLTYPE present_detour(
    IDirect3DDevice9* device,
    const RECT* src,
    const RECT* dst,
    HWND dst_window,
    const RGNDATA* dirty) {
    if (g_no_render.load(std::memory_order_relaxed) && device != nullptr) {
        device->Clear(0, nullptr, D3DCLEAR_TARGET, kBlankColor, 1.0f, 0);
    }

    const std::uint16_t cap = g_fps_cap.load(std::memory_order_relaxed);
    if (cap > 0) {
        const auto target = std::chrono::microseconds(1'000'000 / cap);
        const auto now = std::chrono::steady_clock::now();
        if (g_last_present.time_since_epoch().count() != 0) {
            const auto elapsed = now - g_last_present;
            if (elapsed < target) {
                const auto wait_ms = std::chrono::duration_cast<std::chrono::milliseconds>(target - elapsed).count();
                if (wait_ms > 0) {
                    Sleep(static_cast<DWORD>(wait_ms));
                }
            }
        }
        g_last_present = std::chrono::steady_clock::now();
    } else {
        g_last_present = {};
    }

    return g_present_original(device, src, dst, dst_window, dirty);
}

HRESULT STDMETHODCALLTYPE draw_primitive_detour(
    IDirect3DDevice9* device,
    D3DPRIMITIVETYPE type,
    UINT start_vertex,
    UINT primitive_count) {
    if (g_no_render.load(std::memory_order_relaxed)) {
        return D3D_OK;
    }
    return g_draw_primitive_original(device, type, start_vertex, primitive_count);
}

HRESULT STDMETHODCALLTYPE draw_indexed_primitive_detour(
    IDirect3DDevice9* device,
    D3DPRIMITIVETYPE type,
    INT base_vertex_index,
    UINT min_vertex_index,
    UINT num_vertices,
    UINT start_index,
    UINT prim_count) {
    if (g_no_render.load(std::memory_order_relaxed)) {
        return D3D_OK;
    }
    return g_draw_indexed_primitive_original(
        device, type, base_vertex_index, min_vertex_index, num_vertices, start_index, prim_count);
}

HRESULT STDMETHODCALLTYPE draw_primitive_up_detour(
    IDirect3DDevice9* device,
    D3DPRIMITIVETYPE type,
    UINT primitive_count,
    const void* vertex_stream_zero_data,
    UINT vertex_stream_zero_stride) {
    if (g_no_render.load(std::memory_order_relaxed)) {
        return D3D_OK;
    }
    return g_draw_primitive_up_original(
        device, type, primitive_count, vertex_stream_zero_data, vertex_stream_zero_stride);
}

HRESULT STDMETHODCALLTYPE draw_indexed_primitive_up_detour(
    IDirect3DDevice9* device,
    D3DPRIMITIVETYPE type,
    UINT min_vertex_index,
    UINT num_vertices,
    UINT primitive_count,
    const void* index_data,
    D3DFORMAT index_data_format,
    const void* vertex_stream_zero_data,
    UINT vertex_stream_zero_stride) {
    if (g_no_render.load(std::memory_order_relaxed)) {
        return D3D_OK;
    }
    return g_draw_indexed_primitive_up_original(
        device,
        type,
        min_vertex_index,
        num_vertices,
        primitive_count,
        index_data,
        index_data_format,
        vertex_stream_zero_data,
        vertex_stream_zero_stride);
}

void check_mh(MH_STATUS status, const char* what) {
    if (status != MH_OK) {
        throw Error(ErrorCode::kInternal, std::string("cannot ") + what + ": " + MH_StatusToString(status));
    }
}

void hook_slot(void* target, void* detour, void** original, const char* name) {
    check_mh(MH_CreateHook(target, detour, original), name);
    check_mh(MH_EnableHook(target), name);
}

}  // namespace

void RenderControl::set(bool no_render, std::uint16_t fps_cap) {
    if (no_render || fps_cap > 0) {
        ensure_hooks_installed();
    }
    g_no_render.store(no_render, std::memory_order_relaxed);
    g_fps_cap.store(fps_cap, std::memory_order_relaxed);
}

void RenderControl::reset() {
    g_no_render.store(false, std::memory_order_relaxed);
    g_fps_cap.store(0, std::memory_order_relaxed);
}

void RenderControl::ensure_hooks_installed() {
    const std::lock_guard lock(mutex_);
    if (installed_) return;

    const HMODULE d3d9 = GetModuleHandleW(L"d3d9.dll");
    if (d3d9 == nullptr) {
        throw Error(ErrorCode::kUnavailable, "d3d9.dll is not loaded in this game client");
    }
    const auto create_d3d9 =
        reinterpret_cast<Direct3DCreate9Fn>(GetProcAddress(d3d9, "Direct3DCreate9"));
    if (create_d3d9 == nullptr) {
        throw Error(ErrorCode::kInternal, "Direct3DCreate9 export not found");
    }

    IDirect3D9* d3d = create_d3d9(D3D_SDK_VERSION);
    if (d3d == nullptr) {
        throw Error(ErrorCode::kInternal, "Direct3DCreate9 returned null");
    }

    HWND dummy_hwnd = CreateWindowExW(
        0, L"STATIC", L"", WS_POPUP, 0, 0, 1, 1, nullptr, nullptr, nullptr, nullptr);
    if (dummy_hwnd == nullptr) {
        d3d->Release();
        throw Error(ErrorCode::kInternal, "failed to create dummy window for D3D9");
    }

    D3DPRESENT_PARAMETERS pp{};
    pp.Windowed = TRUE;
    pp.SwapEffect = D3DSWAPEFFECT_DISCARD;
    pp.BackBufferFormat = D3DFMT_UNKNOWN;
    pp.hDeviceWindow = dummy_hwnd;

    IDirect3DDevice9* dummy_device = nullptr;
    HRESULT hr = d3d->CreateDevice(
        D3DADAPTER_DEFAULT,
        D3DDEVTYPE_HAL,
        dummy_hwnd,
        D3DCREATE_SOFTWARE_VERTEXPROCESSING | D3DCREATE_DISABLE_DRIVER_MANAGEMENT,
        &pp,
        &dummy_device);
    if (FAILED(hr)) {
        hr = d3d->CreateDevice(
            D3DADAPTER_DEFAULT,
            D3DDEVTYPE_HAL,
            dummy_hwnd,
            D3DCREATE_SOFTWARE_VERTEXPROCESSING,
            &pp,
            &dummy_device);
    }

    if (FAILED(hr) || dummy_device == nullptr) {
        DestroyWindow(dummy_hwnd);
        d3d->Release();
        throw Error(ErrorCode::kUnavailable, "cannot create dummy D3D9 device to resolve vtable");
    }

    auto** vtable = *reinterpret_cast<void***>(dummy_device);
    void* present_addr = vtable[17];
    void* draw_prim_addr = vtable[81];
    void* draw_idx_prim_addr = vtable[82];
    void* draw_prim_up_addr = vtable[83];
    void* draw_idx_prim_up_addr = vtable[84];

    dummy_device->Release();
    d3d->Release();
    DestroyWindow(dummy_hwnd);

    const MH_STATUS started = MH_Initialize();
    if (started != MH_ERROR_ALREADY_INITIALIZED) {
        check_mh(started, "initialize MinHook for D3D9");
    }

    hook_slot(present_addr, reinterpret_cast<void*>(&present_detour),
              reinterpret_cast<void**>(&g_present_original), "hook D3D9 Present");
    hook_slot(draw_prim_addr, reinterpret_cast<void*>(&draw_primitive_detour),
              reinterpret_cast<void**>(&g_draw_primitive_original), "hook D3D9 DrawPrimitive");
    hook_slot(draw_idx_prim_addr, reinterpret_cast<void*>(&draw_indexed_primitive_detour),
              reinterpret_cast<void**>(&g_draw_indexed_primitive_original), "hook D3D9 DrawIndexedPrimitive");
    hook_slot(draw_prim_up_addr, reinterpret_cast<void*>(&draw_primitive_up_detour),
              reinterpret_cast<void**>(&g_draw_primitive_up_original), "hook D3D9 DrawPrimitiveUP");
    hook_slot(draw_idx_prim_up_addr, reinterpret_cast<void*>(&draw_indexed_primitive_up_detour),
              reinterpret_cast<void**>(&g_draw_indexed_primitive_up_original), "hook D3D9 DrawIndexedPrimitiveUP");

    installed_ = true;
    diag::log("D3D9 render hooks installed");
}

}  // namespace nosvibebot::game