import { fileURLToPath, URL } from "node:url"
import tailwindcss from "@tailwindcss/vite"
import vue from "@vitejs/plugin-vue"
import { defineConfig } from "vite"
export default defineConfig({
  base: "/", plugins: [vue(), tailwindcss()], resolve: { alias: { "@": fileURLToPath(new URL("../src", import.meta.url)) } },
  build: { outDir: fileURLToPath(new URL("../../../../.local/terminal-ghidra-598", import.meta.url)), emptyOutDir: true,
    rollupOptions: { input: [
      fileURLToPath(new URL("./terminal-ghidra-598.fixture.html", import.meta.url)),
      fileURLToPath(new URL("./check-terminal-ghidra-598.html", import.meta.url)),
      fileURLToPath(new URL("./check-project-statistics.html", import.meta.url)),
      fileURLToPath(new URL("./check-ghidra-editor.html", import.meta.url)),
    ] } },
})
