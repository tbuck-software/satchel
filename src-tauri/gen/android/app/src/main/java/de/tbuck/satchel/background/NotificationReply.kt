package de.tbuck.satchel.background

import android.app.NotificationManager
import android.app.PendingIntent
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.os.Bundle
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.RemoteInput
import androidx.work.BackoffPolicy
import androidx.work.ExistingWorkPolicy
import androidx.work.ListenableWorker.Result
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.OutOfQuotaPolicy
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import androidx.work.multiprocess.RemoteCoroutineWorker
import androidx.work.multiprocess.RemoteListenableWorker
import androidx.work.multiprocess.RemoteWorkerService
import androidx.work.workDataOf
import de.tbuck.satchel.MainActivity
import de.tbuck.satchel.R
import org.json.JSONObject
import java.io.File
import java.io.FileOutputStream
import java.util.UUID
import java.util.concurrent.TimeUnit

/** A reply typed into a notification, as the banner promised to send it. */
data class PendingReply(
  val replyId: String,
  val messageId: String,
  val threadId: String,
  val accountId: String,
  val target: String,
  val text: String,
) {
  fun toJson(): JSONObject = JSONObject()
    .put("replyId", replyId)
    .put("messageId", messageId)
    .put("threadId", threadId)
    .put("accountId", accountId)
    .put("target", target)
    .put("text", text)

  companion object {
    fun fromJson(json: JSONObject) = PendingReply(
      json.getString("replyId"),
      json.getString("messageId"),
      json.getString("threadId"),
      json.getString("accountId"),
      json.getString("target"),
      json.getString("text"),
    )
  }
}

/** Replies stay in app-private files until Rust has them in the Outbox or the drafts. */
object PendingReplies {
  private const val DIRECTORY = "notification-replies"

  private fun directory(context: Context) = File(context.filesDir, DIRECTORY)

  private fun file(context: Context, replyId: String) = File(directory(context), "$replyId.json")

  fun save(context: Context, reply: PendingReply): Boolean = runCatching {
    val directory = directory(context)
    check(directory.mkdirs() || directory.isDirectory)
    val temporary = File(directory, "${reply.replyId}.tmp")
    FileOutputStream(temporary).use {
      it.write(reply.toJson().toString().toByteArray())
      it.fd.sync()
    }
    check(temporary.renameTo(file(context, reply.replyId)))
  }.onFailure { Log.e(TAG, "Unable to keep a notification reply", it) }.isSuccess

  fun load(context: Context, replyId: String): PendingReply? = runCatching {
    PendingReply.fromJson(JSONObject(file(context, replyId).readText()))
  }.getOrNull()

  fun remove(context: Context, replyId: String) {
    file(context, replyId).delete()
  }

  fun ids(context: Context): List<String> =
    directory(context).list().orEmpty().filter { it.endsWith(".json") }.map { it.removeSuffix(".json") }
}

object NotificationReplyScheduler {
  private const val REPLY_ID = "replyId"

  fun enqueue(context: Context, replyId: String) {
    val component = ComponentName(context.packageName, RemoteWorkerService::class.java.name)
    // Only the id travels: the text may exceed WorkManager's input limit.
    val request = OneTimeWorkRequestBuilder<NotificationReplyWorker>()
      .setInputData(workDataOf(
        REPLY_ID to replyId,
        RemoteListenableWorker.ARGUMENT_PACKAGE_NAME to component.packageName,
        RemoteListenableWorker.ARGUMENT_CLASS_NAME to component.className,
      ))
      .setBackoffCriteria(BackoffPolicy.EXPONENTIAL, 15, TimeUnit.SECONDS)
      .setExpedited(OutOfQuotaPolicy.RUN_AS_NON_EXPEDITED_WORK_REQUEST)
      .build()
    WorkManager.getInstance(context)
      .enqueueUniqueWork("satchel-notification-reply:$replyId", ExistingWorkPolicy.KEEP, request)
  }

  /** Replies a worker gave up on are tried again when the app starts. */
  fun resume(context: Context) {
    PendingReplies.ids(context).forEach { enqueue(context, it) }
  }

  internal fun replyId(params: WorkerParameters): String? = params.inputData.getString(REPLY_ID)
}

/** Takes the text off the notification's RemoteInput. */
internal object NotificationReplyIntake {
  fun accept(
    context: Context,
    intent: Intent,
    schedule: (Context, String) -> Unit = NotificationReplyScheduler::enqueue,
  ) {
    fun extra(key: String) = intent.getStringExtra(key)?.takeIf { it.isNotBlank() && it.length <= 512 }
    val messageId = extra(SatchelNotifications.EXTRA_EVENT_ID) ?: return
    val threadId = extra(SatchelNotifications.EXTRA_THREAD_ID) ?: return
    val accountId = extra(SatchelNotifications.EXTRA_ACCOUNT_ID) ?: return
    val target = extra(SatchelNotifications.EXTRA_REPLY_TARGET) ?: return
    val text = RemoteInput.getResultsFromIntent(intent)
      ?.getCharSequence(SatchelNotifications.KEY_REPLY_TEXT)?.toString()?.trim().orEmpty()
    if (text.isEmpty()) {
      // Posting again stops the input's spinner.
      SatchelNotifications.showReplying(context, messageId, null)
      return
    }
    val reply = PendingReply(UUID.randomUUID().toString(), messageId, threadId, accountId, target, text)
    if (!PendingReplies.save(context, reply)) {
      NotificationReplyFeedback.failed(context, reply)
      return
    }
    SatchelNotifications.showReplying(context, messageId, text)
    schedule(context, reply.replyId)
  }
}

class NotificationReplyWorker(context: Context, private val params: WorkerParameters) :
  RemoteCoroutineWorker(context, params) {
  override suspend fun doRemoteWork(): Result {
    val replyId = NotificationReplyScheduler.replyId(params) ?: return Result.failure()
    return runNotificationReply(applicationContext, replyId, runAttemptCount)
  }
}

internal fun runNotificationReply(
  context: Context,
  replyId: String,
  attempt: Int,
  deliver: (Context, String, String) -> String? = { app, path, request ->
    NotificationActionNative.deliverNotificationReply(app, path, request)
  },
): Result {
  val reply = PendingReplies.load(context, replyId) ?: return Result.success()
  val request = reply.toJson().put(
    "emptySubject",
    NativeUiStrings.get(context, NativeUiStrings.REPLY_SUBJECT_FALLBACK),
  )
  val database = context.dataDir.resolve("satchel/satchel.db")
  val status = runCatching {
    JSONObject(deliver(context, database.absolutePath, request.toString()) ?: "").getString("status")
  }.onFailure { Log.w(TAG, "Notification reply failed", it) }.getOrNull()
  return NotificationReplyFeedback.settle(context, reply, status, attempt)
}

/** What the worker leaves on screen; `status` is Rust's `HeadlessOutcome`. */
internal object NotificationReplyFeedback {
  private const val TAG_REPLY = "satchel.notification-reply"
  private const val LAST_ATTEMPT = 5

  fun settle(context: Context, reply: PendingReply, status: String?, attempt: Int): Result {
    val stored = status == "sent" || status == "draft" || status == "outbox" || status == "pending"
    if ((!stored || status == "pending") && attempt < LAST_ATTEMPT) return Result.retry()
    if (!stored) {
      // The file stays for the next app start.
      failed(context, reply)
      return Result.success()
    }
    PendingReplies.remove(context, reply.replyId)
    SatchelNotifications.dismissThreads(context, listOf(reply.threadId))
    when (status) {
      "draft" -> show(
        context, reply,
        NativeUiStrings.get(context, NativeUiStrings.REPLY_DRAFT_TITLE),
        NativeUiStrings.get(context, NativeUiStrings.REPLY_DRAFT_MESSAGE),
      )
      "outbox", "pending" -> show(
        context, reply,
        NativeUiStrings.get(context, NativeUiStrings.REPLY_OUTBOX_TITLE),
        NativeUiStrings.get(context, NativeUiStrings.REPLY_OUTBOX_MESSAGE),
      )
      else -> context.getSystemService(NotificationManager::class.java)
        .cancel(TAG_REPLY, reply.replyId.hashCode())
    }
    return Result.success()
  }

  /** The text is in neither the Outbox nor the drafts: show it so it can be copied. */
  fun failed(context: Context, reply: PendingReply) {
    val action = NativeUiStrings.get(context, NativeUiStrings.REPLY)
    show(
      context, reply,
      NativeUiStrings.get(context, NativeUiStrings.ACTION_FAILED_TITLE),
      NativeUiStrings.format(context, NativeUiStrings.ACTION_NOT_APPLIED_MESSAGE, "action", action) +
        "\n\n" + reply.text,
    )
  }

  private fun show(context: Context, reply: PendingReply, title: String, message: String) {
    SatchelNotifications.ensureChannel(context)
    val open = Intent(context, MainActivity::class.java).apply {
      flags = Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP
      putExtra(SatchelNotifications.EXTRA_THREAD_ID, reply.threadId)
    }
    val notification = NotificationCompat.Builder(context, SatchelNotifications.CHANNEL_ID)
      .setSmallIcon(R.drawable.ic_notification)
      .setContentTitle(title)
      .setContentText(message)
      .setStyle(NotificationCompat.BigTextStyle().bigText(message))
      .setContentIntent(PendingIntent.getActivity(
        context,
        reply.replyId.hashCode() and Int.MAX_VALUE,
        open,
        PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
      ))
      .addExtras(Bundle().apply { putString(SatchelNotifications.EXTRA_THREAD_ID, reply.threadId) })
      .setCategory(NotificationCompat.CATEGORY_STATUS)
      .setAutoCancel(true)
      .setOnlyAlertOnce(true)
      .build()
    context.getSystemService(NotificationManager::class.java)
      .notify(TAG_REPLY, reply.replyId.hashCode(), notification)
  }
}

private const val TAG = "SatchelNotificationReply"
