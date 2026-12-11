import { fileURLToPath, URL } from "node:url"
import tailwindcss from "@tailwindcss/vite"
import vue from "@vitejs/plugin-vue"
import { defineConfig } from "vite"
export default defineConfig({
  server: { allowedHosts: ["localhost", "127.0.0.1", "server-mcp-hand"] },
  base: "/", plugins: [vue(), tailwindcss()], resolve: { alias: { "@": fileURLToPath(new URL("../src", import.meta.url)) } },
  build: { outDir: fileURLToPath(new URL("../../../../.local/skills-manager-ux", import.meta.url)), emptyOutDir: true,
    rollupOptions: { input: fileURLToPath(new URL("./skills-manager-ux.fixture.html", import.meta.url)) } },
})
