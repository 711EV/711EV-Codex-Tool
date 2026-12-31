export type ProfileKind = "chat_gpt_account" | "custom_api";

export interface DiscoveredProvider {
  id: string;
  sourceFile: string;
  active: boolean;
}

export interface DiscoveredConfigProfile {
  name: string;
  sourceFile: string;
  providerId: string | null;
  active: boolean;
}

export interface Profile {
  id: string;
  name: string;
  kind: ProfileKind;
  codexHome: string;
  providerId: string;
  appPath: string | null;
  discoverySource: string;
  discoveryState: "active" | "pending" | "unavailable";
  lastSeenAt: string | null;
  unavailableReason: string | null;
  providers: DiscoveredProvider[];
  configProfiles: DiscoveredConfigProfile[];
  createdAt: string;
  updatedAt: string;
}

export interface AppState {
  dataDir: string;
  platform: string;
  profiles: Profile[];
}

export interface ApplicationUpdate {
  currentVersion: string;
  version: string;
  date: string | null;
  body: string | null;
}

export interface UpdateDownloadProgress {
  phase: "connecting" | "downloading" | "installing" | "restarting";
  downloadedBytes: number;
  totalBytes: number | null;
  percent: number | null;
}

export interface DiscoveryReport {
  candidatesScanned: number;
  discoveredCount: number;
  addedCount: number;
  refreshedCount: number;
  removedCount: number;
  unavailableCount: number;
  profiles: Profile[];
  issues: Array<{ profileId: string; message: string }>;
}

export interface ProviderBucket {
  profileId: string;
  providerId: string;
  isCurrent: boolean;
  configured: boolean;
}

export interface ProviderWorkspaceSnapshot {
  providerBuckets: ProviderBucket[];
}

export interface ProviderCounts {
  activeRootThreadCount: number | null;
  archivedThreadCount: number | null;
  internalThreadCount: number | null;
  totalBytes: number | null;
}

export interface SessionStats {
  providers: Record<string, ProviderCounts>;
  warning: string | null;
}

export interface ProviderConfigInput {
  profileId: string;
  providerId: string;
  baseUrl?: string | null;
  apiKey?: string | null;
  template?: string | null;
}

export interface ProviderConfigTemplate {
  id: string;
  fixedProviderId: string;
  fixedBaseUrl: string;
}

export interface ProviderConfigView {
  profileId: string;
  providerId: string;
  baseUrl: string | null;
  envKey: string | null;
  requiresOpenaiAuth: boolean | null;
  experimentalBearerTokenPresent: boolean;
  authJsonApiKeyPresent: boolean;
  activeKeyFilesMatchDatabase: boolean;
  configFile: string;
  authFile: string;
  authKind: string;
  authStorage: string;
  officialAuthSnapshotStatus: string;
  officialAuthCapturedAt: string | null;
  apiKeyMasked: string | null;
  managedByTool: boolean;
  configured: boolean;
  canSwitch: boolean;
  switchBlockedReason: string | null;
  hasPendingChanges: boolean;
  configFingerprint: string;
}

export interface ProviderSwitchResult {
  profileId: string;
  providerId: string;
  configFile: string;
  authFile: string;
  restarted: boolean;
  warning: string | null;
}
