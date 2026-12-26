import { useOutletContext } from "react-router-dom";
import type { Migration, ProviderCapability } from "../api/types";

/** What the shell gives to each step. It draws a step only with a job that it has read for this visit. */
export interface Wizard {
  migration: Migration;
  /** Takes the job as the server has just answered it. */
  setMigration: (migration: Migration) => void;
  providers: ProviderCapability[];
}

export const useWizard = () => useOutletContext<Wizard>();
