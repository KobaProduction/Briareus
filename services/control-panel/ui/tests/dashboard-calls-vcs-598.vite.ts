import { fileURLToPath, URL } from "node:url"
import tailwindcss from "@tailwindcss/vite"
import vue from "@vitejs/plugin-vue"
import { defineConfig } from "vite"
export default defineConfig({
  base: "/", plugins: [vue(), tailwindcss()], resolve: { alias: { "@": fileURLToPath(new URL("../src", import.meta.url)) } },
  build: { outDir: fileURLToPath(new URL("../../../../.local/dashboard-calls-vcs-598", import.meta.url)), emptyOutDir: true,
    rollupOptions: { input: [
      fileURLToPath(new URL("./dashboard-calls-vcs-598.fixture.html", import.meta.url)),
      fileURLToPath(new URL("./check-dashboard-calls-vcs-598.html", import.meta.url)),
    ] } },
})
