package de.tbuck.satchel.background

import android.app.NotificationManager
import android.app.PendingIntent
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.os.Build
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
import java.nio.file.Files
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
  val chat: Boolean = false,
  val encrypted: Boolean = false,
) {
  fun toJson(): JSONObject = JSONObject()
    .put("replyId", replyId)
    .put("messageId", messageId)
    .put("threadId", threadId)
    .put("accountId", accountId)
    .put("target", target)
    .put("text", text)
    .put("chat", chat)
    .put("encrypted", encrypted)

  companion object {
    fun fromJson(json: JSONObject) = PendingReply(
      json.getString("replyId"),
      json.getString("messageId"),
      json.getString("threadId"),
      json.getString("accountId"),
      json.getString("target"),
      json.getString("text"),
      json.optBoolean("chat"),
      json.optBoolean("encrypted"),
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
  }.onFailure { if (!isGone(context, replyId)) Log.w(TAG, "Unable to read a notification reply", it) }
    .getOrNull()

  /** Confirmed absent, as opposed to unreadable. */
  fun isGone(context: Context, replyId: String): Boolean =
    Files.notExists(file(context, replyId).toPath())

  fun remove(context: Context, replyId: String) {
    if (!file(context, replyId).delete() && !isGone(context, replyId)) {
      Log.w(TAG, "Unable to remove a notification reply")
    }
  }

  fun ids(context: Context): List<String> =
    directory(context).list().orEmpty().filter { it.endsWith(".json") }.map { it.removeSuffix(".json") }
}

object NotificationReplyScheduler {
  private const val REPLY_ID = "replyId"

  /**
   * Below Android 12 a lock screen reply cannot be made to ask for the unlock,
   * and expedited work needs a foreground service: Reply opens the app there.
   */
  val supported: Boolean get() = Build.VERSION.SDK_INT >= Build.VERSION_CODES.S

  fun enqueue(context: Context, replyId: String): Boolean =
    schedule<NotificationReplyWorker>(context, "satchel-notification-reply:$replyId", replyId)

  fun undo(context: Context, replyId: String): Boolean =
    schedule<NotificationReplyUndoWorker>(context, "satchel-notification-reply-undo:$replyId", replyId)

  private inline fun <reified W : RemoteCoroutineWorker> schedule(
    context: Context,
    name: String,
    replyId: String,
  ): Boolean {
    if (!supported) return false
    val component = ComponentName(context.packageName, RemoteWorkerService::class.java.name)
    // Only the id travels: the text may exceed WorkManager's input limit.
    val request = OneTimeWorkRequestBuilder<W>()
      .setInputData(workDataOf(
        REPLY_ID to replyId,
        RemoteListenableWorker.ARGUMENT_PACKAGE_NAME to component.packageName,
        RemoteListenableWorker.ARGUMENT_CLASS_NAME to component.className,
      ))
      .setBackoffCriteria(BackoffPolicy.EXPONENTIAL, 15, TimeUnit.SECONDS)
      .setExpedited(OutOfQuotaPolicy.RUN_AS_NON_EXPEDITED_WORK_REQUEST)
      .build()
    WorkManager.getInstance(context).enqueueUniqueWork(name, ExistingWorkPolicy.KEEP, request)
    return true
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
    schedule: (Context, String) -> Unit = { app, id -> NotificationReplyScheduler.enqueue(app, id) },
  ) {
    if (!NotificationReplyScheduler.supported) return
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
    val reply = PendingReply(
      UUID.randomUUID().toString(), messageId, threadId, accountId, target, text,
      intent.getBooleanExtra(SatchelNotifications.EXTRA_REPLY_CHAT, false),
      intent.getBooleanExtra(SatchelNotifications.EXTRA_REPLY_ENCRYPTED, false),
    )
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

class NotificationReplyUndoWorker(context: Context, private val params: WorkerParameters) :
  RemoteCoroutineWorker(context, params) {
  override suspend fun doRemoteWork(): Result {
    val replyId = NotificationReplyScheduler.replyId(params) ?: return Result.failure()
    runNotificationReplyUndo(applicationContext, replyId)
    return Result.success()
  }
}

/** Rust's `execute_notification_reply`: database path and a request with an `op`. */
internal typealias ReplyNative = (Context, String, String) -> String?

private val nativeReply: ReplyNative = { app, path, request ->
  NotificationActionNative.deliverNotificationReply(app, path, request)
}

private fun call(context: Context, native: ReplyNative, request: JSONObject): JSONObject? {
  val database = context.dataDir.resolve("satchel/satchel.db")
  return runCatching {
    JSONObject(native(context, database.absolutePath, request.toString()) ?: "")
  }.onFailure { Log.w(TAG, "Notification reply failed", it) }.getOrNull()
}

internal fun runNotificationReply(
  context: Context,
  replyId: String,
  attempt: Int,
  native: ReplyNative = nativeReply,
): Result {
  // Only once the text is gone here may Rust forget that it has it.
  fun acknowledge() {
    if (PendingReplies.isGone(context, replyId)) {
      call(context, native, JSONObject().put("op", "ack").put("replyId", replyId))
    }
  }
  val reply = PendingReplies.load(context, replyId) ?: run {
    // Gone: an earlier run stopped between removing it and saying so.
    if (PendingReplies.isGone(context, replyId)) {
      acknowledge()
      return Result.success()
    }
    // Unreadable for now; the file stays for the next app start.
    return if (attempt < NotificationReplyFeedback.LAST_ATTEMPT) Result.retry() else Result.success()
  }
  fun request(op: String) = reply.toJson()
    .put("op", op)
    .put("emptySubject", NativeUiStrings.get(context, NativeUiStrings.REPLY_SUBJECT_FALLBACK))
  var answer = call(context, native, request("queue"))
  if (answer?.optString("status") == "queued") {
    if (answer.optLong("undoSeconds") > 0) {
      SatchelNotifications.showReplying(context, reply.messageId, reply.text, replyId)
    }
    answer = call(context, native, request("deliver"))
  }
  val result = NotificationReplyFeedback.settle(context, reply, answer?.optString("status"), attempt)
  acknowledge()
  return result
}

internal fun runNotificationReplyUndo(
  context: Context,
  replyId: String,
  native: ReplyNative = nativeReply,
) {
  val reply = PendingReplies.load(context, replyId) ?: return
  val answer = call(context, native, JSONObject().put("op", "undo").put("replyId", replyId))
  // Too late: the reply worker reports what became of it.
  if (answer?.optString("status") == "undone") NotificationReplyFeedback.undone(context, reply)
}

/** What the worker leaves on screen; `status` is Rust's `HeadlessOutcome`. */
internal object NotificationReplyFeedback {
  private const val TAG_REPLY = "satchel.notification-reply"
  const val LAST_ATTEMPT = 5

  fun settle(context: Context, reply: PendingReply, status: String?, attempt: Int): Result {
    val stored = status in listOf("sent", "draft", "undone", "outbox", "pending", "delivery_unknown")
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
        NativeUiStrings.get(
          context,
          if (reply.chat) NativeUiStrings.REPLY_CHAT_DRAFT_MESSAGE else NativeUiStrings.REPLY_DRAFT_MESSAGE,
        ),
        openChat = reply.chat,
      )
      "delivery_unknown" -> show(
        context, reply,
        NativeUiStrings.get(context, NativeUiStrings.REPLY_UNKNOWN_TITLE),
        NativeUiStrings.get(context, NativeUiStrings.REPLY_UNKNOWN_MESSAGE),
      )
      "undone" -> undone(context, reply)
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

  fun undone(context: Context, reply: PendingReply) {
    SatchelNotifications.dismissThreads(context, listOf(reply.threadId))
    show(
      context, reply,
      NativeUiStrings.get(context, NativeUiStrings.REPLY_DRAFT_TITLE),
      NativeUiStrings.get(context, NativeUiStrings.REPLY_UNDONE_MESSAGE),
    )
  }

  /** Never with the text: a notification can be read without unlocking. */
  fun failed(context: Context, reply: PendingReply) {
    val action = NativeUiStrings.get(context, NativeUiStrings.REPLY)
    show(
      context, reply,
      NativeUiStrings.get(context, NativeUiStrings.ACTION_FAILED_TITLE),
      NativeUiStrings.format(context, NativeUiStrings.ACTION_NOT_APPLIED_MESSAGE, "action", action),
    )
  }

  private fun show(
    context: Context,
    reply: PendingReply,
    title: String,
    message: String,
    openChat: Boolean = false,
  ) {
    SatchelNotifications.ensureChannel(context)
    val open = Intent(context, MainActivity::class.java).apply {
      flags = Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP
      putExtra(SatchelNotifications.EXTRA_THREAD_ID, reply.threadId)
      // The kept line is in the chat's composer.
      if (openChat) {
        putExtra(SatchelNotifications.EXTRA_ACTION_ID, SatchelNotifications.ACTION_REPLY)
        putExtra(SatchelNotifications.EXTRA_REPLY_CHAT, true)
      }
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
