import { copyFile, mkdir, rm } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { build } from "esbuild";

const scriptDir = path.dirname(fileURLToPath(import.meta.url));
const webRoot = path.resolve(scriptDir, "..");
const distDir = path.join(webRoot, "dist");

await rm(distDir, { recursive: true, force: true });
await mkdir(distDir, { recursive: true });

await build({
  entryPoints: [path.join(webRoot, "src", "main.ts")],
  outfile: path.join(distDir, "app.js"),
  bundle: true,
  format: "esm",
  target: "es2022",
  minify: true,
  sourcemap: false,
  legalComments: "none"
});

await copyFile(path.join(webRoot, "index.html"), path.join(distDir, "index.html"));
await copyFile(path.join(webRoot, "src", "styles.css"), path.join(distDir, "styles.css"));
