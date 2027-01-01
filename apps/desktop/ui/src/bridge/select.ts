export interface BridgeEnv {
  dev: boolean;
  mode: string;
  hasTauri: boolean;
}

/** Only for Playwright: Vite `ui-test` mode outside Tauri. */
export function shouldUseMock({ dev, mode, hasTauri }: BridgeEnv): boolean {
  return dev && mode === 'ui-test' && !hasTauri;
}
