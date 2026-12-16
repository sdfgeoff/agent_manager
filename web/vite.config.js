import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import { readFileSync } from "node:fs";
export default defineConfig({
  plugins: [
    react(),
    {
      name: "cad-importer-notices",
      generateBundle() {
        for (const name of ["license.occt.txt", "license.occt-import-js.txt"])
          this.emitFile({
            type: "asset",
            fileName: `cad-importer/${name}`,
            source: readFileSync(
              new URL(
                `./node_modules/occt-import-js/dist/${name}`,
                import.meta.url,
              ),
            ),
          });
        this.emitFile({
          type: "asset",
          fileName: "cad-importer/NOTICE.txt",
          source:
            "STEP previews use occt-import-js 0.0.23 (LGPL-2.1) and Open CASCADE Technology (LGPL-2.1 with its additional exception).\nThe importer JavaScript and WebAssembly are distributed unchanged as separate assets and may be replaced/relinked.\n\nLicences:\n/cad-importer/license.occt-import-js.txt\n/cad-importer/license.occt.txt\n\nCorresponding source and build instructions:\nhttps://github.com/kovacsv/occt-import-js/tree/0.0.23\nhttps://github.com/kovacsv/occt-import-js/blob/0.0.23/CMakeLists.txt\n",
        });
      },
    },
  ],
  server: {
    proxy: {
      "/api": { target: "http://127.0.0.1:8080", ws: true },
      "/healthz": "http://127.0.0.1:8080",
    },
  },
  build: { target: "es2022" },
});
