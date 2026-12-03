import { mkdirSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";
import { versions } from "./version.mjs";

const { GITHUB_REPOSITORY, RELEASE_TAG, TAURI_UPDATER_PUBLIC_KEY } = process.env;
const version = versions();
const output = process.argv[2];
const pubkey = TAURI_UPDATER_PUBLIC_KEY?.trim();

if (RELEASE_TAG !== `v${version}`) {
  throw new Error(`A stable release needs tag v${version}.`);
}
if (!GITHUB_REPOSITORY || !/^[\w.-]+\/[\w.-]+$/.test(GITHUB_REPOSITORY)) {
  throw new Error("GITHUB_REPOSITORY must identify the release repository.");
}
if (!pubkey || !output) {
  throw new Error("Set TAURI_UPDATER_PUBLIC_KEY and provide the output config path.");
}

const config = {
  bundle: { createUpdaterArtifacts: true },
  plugins: {
    updater: {
      pubkey,
      endpoints: [`https://github.com/${GITHUB_REPOSITORY}/releases/latest/download/latest.json`],
      requireSignedVersion: true,
      windows: { installMode: "passive" },
    },
  },
};
mkdirSync(dirname(output), { recursive: true });
writeFileSync(output, JSON.stringify(config, null, 2) + "\n");
