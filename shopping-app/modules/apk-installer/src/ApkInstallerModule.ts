import { NativeModule, requireNativeModule } from "expo";

/** 自動更新（41_AoiTalk方式）でネイティブが返す新版情報。 */
export interface NativeMobileUpdate {
  version: string;
  url: string;
  notes: string;
  bytes: number | null;
  description: string;
}

export interface UpdateDownloadState {
  enabled: boolean;
  state: "none" | "running" | "ready" | "failed";
  version: string | null;
  url: string | null;
  bytes: number | null;
  dismissed: boolean;
  installedVersion: string;
  installedCode: number;
}

declare class ApkInstallerModule extends NativeModule {
  checkUpdate(manual: boolean): Promise<NativeMobileUpdate | null>;
  startUpdateDownload(update: NativeMobileUpdate): Promise<void>;
  updateDownloadState(): Promise<UpdateDownloadState>;
  installDownloadedUpdate(): Promise<boolean>;
  dismissUpdate(version: string): Promise<void>;
}

export default requireNativeModule<ApkInstallerModule>("ApkInstaller");
