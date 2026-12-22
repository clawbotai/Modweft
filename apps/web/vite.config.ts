import { codeInspectorPlugin } from "code-inspector-plugin";
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

export default defineConfig(({ command }) => ({
  base: "/__call-details__/",
  build: {
    target: "es2022",
  },
  plugins: [
    ...(command === "serve"
      ? [codeInspectorPlugin({
          bundler: "vite",
          editor: "cursor",
          hotKeys: ["ctrlKey"],
          pathType: "absolute",
          ...(process.platform === "darwin" ? { launchType: "open" as const } : {}),
        })]
      : []),
    react(),
  ],
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    host: "127.0.0.1",
  },
}));
