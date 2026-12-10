import { fileURLToPath, URL } from "node:url"
import tailwindcss from "@tailwindcss/vite"
import vue from "@vitejs/plugin-vue"
import { defineConfig } from "vite"
export default defineConfig({
  base: "/", plugins: [vue(), tailwindcss()],
  preview: { allowedHosts: ["server-mcp-hand", "localhost", "127.0.0.1"] },
  resolve: { alias: { "@": fileURLToPath(new URL("../src", import.meta.url)) } },
  build: {
    outDir: fileURLToPath(new URL("../../../../.local/provider-connections-fixture", import.meta.url)),
    emptyOutDir: true,
    rollupOptions: { input: fileURLToPath(new URL("./provider-connections.fixture.html", import.meta.url)) },
  },
})
