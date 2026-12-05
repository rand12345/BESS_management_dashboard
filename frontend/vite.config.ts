import { defineConfig, loadEnv } from "vite";
import react from "@vitejs/plugin-react";
import { VitePWA } from "vite-plugin-pwa";

export default defineConfig(({ command, mode }) => {
  const target = loadEnv(mode, process.cwd(), "BESS_").BESS_BACKEND_URL || "http://127.0.0.1:8080";
  return {
    plugins: [react(), ...(command === "build" ? [{
      name: "bess-ios-install",
      transformIndexHtml: () => [
        { tag: "link", attrs: { rel: "apple-touch-icon", href: "/icons/apple-touch-icon.png" } },
        { tag: "meta", attrs: { name: "apple-mobile-web-app-capable", content: "yes" } },
        { tag: "meta", attrs: { name: "apple-mobile-web-app-status-bar-style", content: "black-translucent" } },
        { tag: "meta", attrs: { name: "apple-mobile-web-app-title", content: "BESS Dashboard" } },
      ],
    }, VitePWA({
      injectRegister: false,
      registerType: "prompt",
      includeManifestIcons: false,
      manifestFilename: "manifest.webmanifest",
      manifest: {
        name: "BESS Dashboard", short_name: "BESS", start_url: "/", scope: "/", display: "standalone",
        theme_color: "#131a20", background_color: "#131a20",
        icons: [
          { src: "/icons/icon-192.png", sizes: "192x192", type: "image/png" },
          { src: "/icons/icon-512.png", sizes: "512x512", type: "image/png" },
          { src: "/icons/icon-maskable-512.png", sizes: "512x512", type: "image/png", purpose: "maskable" },
        ],
      },
      workbox: {
        globPatterns: ["index.html", "assets/**/*.{js,css,woff,woff2}"],
        navigateFallback: "index.html",
        navigateFallbackDenylist: [/^\/api(?:[/?]|$)/, /^\/ws(?:[/?]|$)/, /^\/reauth(?:[/?]|$)/, /^\/admin(?:[/?]|$)/, /^\/cdn-cgi(?:[/?]|$)/],
        runtimeCaching: [],
        skipWaiting: false,
        clientsClaim: true,
      },
    })] : [])],
    server: {
      host: "127.0.0.1",
      port: 5173,
      proxy: {
        "/api": { target },
        "/ws": { target, ws: true },
      },
    },
  };
});
