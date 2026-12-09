import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

export default defineConfig({
  plugins: [react()],
  build: {
    outDir: "dist",
    emptyOutDir: true,
    target: "esnext",
  },
  server: {
    port: 5173,
    proxy: {
      "/v1": {
        target: process.env.GESANG_API_URL ?? "http://127.0.0.1:8080",
        changeOrigin: true,
      },
      "/.well-known": {
        target: process.env.GESANG_API_URL ?? "http://127.0.0.1:8080",
        changeOrigin: true,
      },
    },
  },
});
