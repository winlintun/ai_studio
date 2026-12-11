import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

export default defineConfig({
  plugins: [react()],
  server: {
    port: 1420,
    strictPort: true,
    proxy: {
      "/api": "http://127.0.0.1:1858",
      "/v1": "http://127.0.0.1:1858",
    },
  },
  build: {
    outDir: "dist",
    emptyOutDir: true,
  },
});
