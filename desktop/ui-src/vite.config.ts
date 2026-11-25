import { defineConfig } from "vitest/config";
import { svelte } from "@sveltejs/vite-plugin-svelte";

// Çıktı ../ui (Tauri frontendDist). Göreli yollar: dosyalar uygulamaya gömülür.
export default defineConfig({
  plugins: [svelte()],
  base: "./",
  build: {
    outDir: "../ui",
    emptyOutDir: true,
    target: "es2022",
    sourcemap: false,
  },
  test: {
    environment: "jsdom",
    include: ["src/**/*.test.ts"],
  },
});
