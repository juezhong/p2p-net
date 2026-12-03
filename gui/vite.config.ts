import { defineConfig } from "vitest/config";

// Tauri expects a fixed dev port (see src-tauri/tauri.conf.json).
export default defineConfig({
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    watch: {
      ignored: ["**/src-tauri/**", "**/core/**", "**/target/**"],
    },
  },
  test: {
    environment: "node",
    include: ["src/**/*.test.ts"],
  },
  build: {
    target: "es2021",
    outDir: "dist",
  },
});
