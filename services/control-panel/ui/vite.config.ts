import { fileURLToPath, URL } from "node:url"

import tailwindcss from "@tailwindcss/vite"
import vue from "@vitejs/plugin-vue"
import { defineConfig, loadEnv } from "vite"

export default defineConfig(({ mode }) => {
  const env = loadEnv(mode, process.cwd(), "")
  const backend = env.VITE_CONTROL_PANEL_DEV_BACKEND || "http://localhost:18080"

  return {
    base: "/admin/",
    plugins: [vue(), tailwindcss()],
    resolve: {
      alias: { "@": fileURLToPath(new URL("./src", import.meta.url)) },
    },
    server: {
      // Restrict dev Host headers to loopback and the private Server workspace.
      allowedHosts: ["localhost", "127.0.0.1", "server-mcp-hand"],
      proxy: {
        "/api": {
          target: backend,
          changeOrigin: false,
          ws: true,
        },
      },
    },
  }
})
