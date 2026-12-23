import { reactive } from "vue";
import { call } from "./api";
import type { VoiceCatalog } from "./types";

/**
 * Core-owned voice catalog (cc-core `voice_catalog`). The web renders its option
 * lists and new-project defaults from this payload and keeps no second voice table,
 * language/voice coupling or normalization defaults of its own.
 */
export const voiceCatalog = reactive<{ catalog: VoiceCatalog | null }>({
  catalog: null,
});

let pending: Promise<VoiceCatalog | null> | null = null;

/** Load the catalog once per session; concurrent callers share the same request. */
export async function loadVoiceCatalog(): Promise<VoiceCatalog | null> {
  if (voiceCatalog.catalog) return voiceCatalog.catalog;
  if (!pending) {
    pending = call<VoiceCatalog>("voice_catalog")
      .then((v) => {
        if (v && v.ok) {
          voiceCatalog.catalog = v;
          return v;
        }
        return null;
      })
      .finally(() => {
        pending = null;
      });
  }
  return pending;
}
