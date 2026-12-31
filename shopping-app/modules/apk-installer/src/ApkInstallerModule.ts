import { NativeModule, requireNativeModule } from "expo";

/** 自動更新（通知非依存・アプリ内進捗方式）でネイティブが返す新版情報。 */
export interface NativeMobileUpdate {
  version: string;
  url: string;
  notes: string;
  bytes: number | null;
  description: string;
}

export type InstallDownloadedUpdateResult =
  | "started"
  | "permission_required"
  | "invalid"
  | boolean;

export interface UpdateDownloadState {
  enabled: boolean;
  state: "none" | "running" | "ready" | "failed";
  version: string | null;
  url: string | null;
  bytes: number | null;
  downloadedBytes?: number | null;
  totalBytes?: number | null;
  progressPercent?: number | null;
  statusDetail?: string | null;
  failureReason?: string | null;
  canRequestPackageInstalls?: boolean;
  dismissed: boolean;
  installedVersion: string;
  installedCode: number;
}

declare class ApkInstallerModule extends NativeModule {
  checkUpdate(manual: boolean): Promise<NativeMobileUpdate | null>;
  startUpdateDownload(update: NativeMobileUpdate): Promise<void>;
  cancelUpdateDownload(): Promise<boolean>;
  canRequestPackageInstalls(): Promise<boolean>;
  openInstallPermissionSettings(): Promise<boolean>;
  updateDownloadState(): Promise<UpdateDownloadState>;
  installDownloadedUpdate(): Promise<InstallDownloadedUpdateResult>;
  dismissUpdate(version: string): Promise<void>;
}

export default requireNativeModule<ApkInstallerModule>("ApkInstaller");
