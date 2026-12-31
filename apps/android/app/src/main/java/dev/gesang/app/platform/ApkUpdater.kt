package dev.gesang.app.platform

import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInstaller
import android.net.Uri
import android.os.Build
import android.provider.Settings
import androidx.core.content.FileProvider
import java.io.File
import java.io.FileInputStream

/**
 * Installs a SHA-256-verified APK using `PackageInstaller.Session` (silent self-update on
 * Android 12+ when update ownership is satisfied) with automatic `STATUS_PENDING_USER_ACTION`
 * and `FileProvider` fallbacks so keys and push tokens are preserved in-place.
 */
object ApkUpdater {
    fun otaDir(context: Context): File =
        File(context.cacheDir, "ota").apply { if (!exists()) mkdirs() }

    fun otaApkFile(context: Context): File = File(otaDir(context), "gesang-update.apk")

    fun currentBaseApkPath(context: Context): String? {
        val path: String? = context.applicationInfo.sourceDir
        return if (!path.isNullOrBlank() && File(path).canRead()) path else null
    }

    fun canRequestPackageInstalls(context: Context): Boolean =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            context.packageManager.canRequestPackageInstalls()
        } else {
            true
        }

    fun openInstallPermissionSettings(context: Context) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val intent =
                Intent(
                        Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                        Uri.parse("package:${context.packageName}"),
                    )
                    .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            context.startActivity(intent)
        }
    }

    /**
     * Streams `apkFile` into a `PackageInstaller.Session` requesting silent user-action-less
     * update on Android 12+ and `setRequestUpdateOwnership(true)` on Android 14+.
     */
    fun installWithSession(context: Context, apkFile: File) {
        val installer = context.packageManager.packageInstaller
        val params =
            PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL)
        params.setAppPackageName(context.packageName)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            params.setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED)
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            params.setRequestUpdateOwnership(true)
        }
        val sessionId = installer.createSession(params)
        val session = installer.openSession(sessionId)
        try {
            FileInputStream(apkFile).use { input ->
                session.openWrite("gesang-update.apk", 0, apkFile.length()).use { out ->
                    input.copyTo(out)
                    session.fsync(out)
                }
            }
            val receiverIntent = Intent(context, ApkUpdateReceiver::class.java)
            val flags =
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                    PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_MUTABLE
                } else {
                    PendingIntent.FLAG_UPDATE_CURRENT
                }
            val pendingIntent =
                PendingIntent.getBroadcast(context, sessionId, receiverIntent, flags)
            session.commit(pendingIntent.intentSender)
        } finally {
            session.close()
        }
    }

    fun launchInstaller(context: Context, apkFile: File) {
        try {
            installWithSession(context, apkFile)
        } catch (_: Throwable) {
            val uri =
                FileProvider.getUriForFile(context, "${context.packageName}.fileprovider", apkFile)
            val intent =
                Intent(Intent.ACTION_VIEW)
                    .setDataAndType(uri, "application/vnd.android.package-archive")
                    .addFlags(
                        Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK
                    )
            context.startActivity(intent)
        }
    }
}
