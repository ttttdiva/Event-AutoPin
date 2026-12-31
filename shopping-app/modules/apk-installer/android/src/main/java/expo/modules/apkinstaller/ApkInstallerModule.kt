package expo.modules.apkinstaller

import android.content.Context
import android.content.Intent
import expo.modules.kotlin.functions.Coroutine
import expo.modules.kotlin.modules.Module
import expo.modules.kotlin.modules.ModuleDefinition
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

class ApkInstallerModule : Module() {
  // 自動更新（通知非依存・アプリ内進捗方式）の実体は MobileUpdater。ここはJSへの薄い橋渡し。
  private fun updater(context: Context) = MobileUpdater(context)
  private fun updateUiPrefs(context: Context) =
    context.getSharedPreferences("app.update-ui", Context.MODE_PRIVATE)

  private fun updateMap(update: MobileUpdate): Map<String, Any?> = mapOf(
    "version" to update.version,
    "url" to update.url,
    "notes" to update.notes,
    "bytes" to update.bytes?.toDouble(),
    "description" to update.description
  )

  override fun definition() = ModuleDefinition {
    Name("ApkInstaller")

    AsyncFunction("checkUpdate") Coroutine { manual: Boolean ->
      val context = appContext.reactContext ?: throw Exception("Context is null")
      withContext(Dispatchers.IO) {
        val update = updater(context).available()
        when {
          update == null -> null
          !manual && updateUiPrefs(context).getString("dismissedVersion", null) == update.version -> null
          else -> updateMap(update)
        }
      }
    }

    AsyncFunction("startUpdateDownload") Coroutine { update: Map<String, Any?> ->
      val context = appContext.reactContext ?: throw Exception("Context is null")
      val version = update["version"] as? String ?: throw IllegalArgumentException("version")
      val url = update["url"] as? String ?: throw IllegalArgumentException("url")
      val notes = update["notes"] as? String ?: ""
      val bytes = (update["bytes"] as? Number)?.toLong()?.takeIf { it > 0L }
      updateUiPrefs(context).edit()
        .remove("updateReadyDismissed").remove("dismissedVersion").apply()
      withContext(Dispatchers.IO) {
        updater(context).enqueue(MobileUpdate(version, url, notes, bytes))
      }
    }

    AsyncFunction("cancelUpdateDownload") Coroutine { ->
      val context = appContext.reactContext ?: throw Exception("Context is null")
      withContext(Dispatchers.IO) {
        updater(context).cancelDownload()
      }
    }

    AsyncFunction("canRequestPackageInstalls") Coroutine { ->
      val context = appContext.reactContext ?: throw Exception("Context is null")
      updater(context).canRequestPackageInstalls()
    }

    AsyncFunction("openInstallPermissionSettings") Coroutine { ->
      val context = appContext.reactContext ?: throw Exception("Context is null")
      updater(context).openInstallPermissionSettings()
    }

    AsyncFunction("updateDownloadState") Coroutine { ->
      val context = appContext.reactContext ?: throw Exception("Context is null")
      withContext(Dispatchers.IO) {
        val updater = updater(context)
        val snapshot = updater.downloadState()
        val prefs = updateUiPrefs(context)
        val canInstall = updater.canRequestPackageInstalls()
        if (snapshot == null) {
          mapOf<String, Any?>(
            "enabled" to updater.enabled,
            "state" to "none",
            "version" to null,
            "url" to null,
            "bytes" to null,
            "downloadedBytes" to null,
            "totalBytes" to null,
            "progressPercent" to null,
            "statusDetail" to "none",
            "failureReason" to null,
            "canRequestPackageInstalls" to canInstall,
            "dismissed" to false,
            "installedVersion" to updater.installedVersion,
            "installedCode" to updater.installedCode.toDouble()
          )
        } else {
          val update = snapshot.update
          mapOf<String, Any?>(
            "enabled" to updater.enabled,
            "state" to when (snapshot.state) {
              UpdateDownloadState.None -> "none"
              UpdateDownloadState.Running -> "running"
              UpdateDownloadState.Ready -> "ready"
              UpdateDownloadState.Failed -> "failed"
            },
            "version" to update.version,
            "url" to update.url,
            "bytes" to update.bytes?.toDouble(),
            "downloadedBytes" to snapshot.downloadedBytes?.toDouble(),
            "totalBytes" to snapshot.totalBytes?.toDouble(),
            "progressPercent" to snapshot.progressPercent,
            "statusDetail" to snapshot.statusDetail,
            "failureReason" to snapshot.failureReason,
            "canRequestPackageInstalls" to snapshot.canRequestPackageInstalls,
            "dismissed" to (
              prefs.getString("updateReadyDismissed", null) == update.version ||
                prefs.getString("dismissedVersion", null) == update.version
              ),
            "installedVersion" to updater.installedVersion,
            "installedCode" to updater.installedCode.toDouble()
          )
        }
      }
    }

    AsyncFunction("installDownloadedUpdate") Coroutine { ->
      val context = appContext.reactContext ?: throw Exception("Context is null")
      val updater = updater(context)
      if (!updater.canRequestPackageInstalls()) {
        return@Coroutine "permission_required"
      }
      val intent = withContext(Dispatchers.IO) { updater.installer() }
        ?: return@Coroutine "invalid"
      val activity = appContext.currentActivity
      if (activity != null) {
        activity.startActivity(intent)
      } else {
        context.startActivity(intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
      }
      "started"
    }

    AsyncFunction("dismissUpdate") { version: String ->
      val context = appContext.reactContext ?: throw Exception("Context is null")
      updateUiPrefs(context).edit()
        .putString("updateReadyDismissed", version)
        .putString("dismissedVersion", version)
        .apply()
    }
  }
}
