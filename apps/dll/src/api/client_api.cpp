#include <windows.h>

#include <cstdint>

#include "api/api.hpp"

namespace nosvibebot::api {

void register_client_api(Router& router, game::RenderControl& render) {
    router.add("client.ping", [started_at = GetTickCount64()](const nlohmann::json&) -> nlohmann::json {
        return {{"uptimeMs", GetTickCount64() - started_at}};
    });
    router.add("client.setRender", [&render](const nlohmann::json& params) -> nlohmann::json {
        const bool no_render = params.value("noRender", false);
        const auto fps_cap = params.value("fpsCap", std::uint16_t{0});
        render.set(no_render, fps_cap);
        return nullptr;
    });
}

}  // namespace nosvibebot::api