package de.tbuck.satchel.background

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.os.PersistableBundle
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.BitmapShader
import android.graphics.Canvas
import android.graphics.Matrix
import android.graphics.Paint
import android.graphics.Shader
import android.util.Base64
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.service.notification.StatusBarNotification
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.app.RemoteInput
import androidx.core.content.ContextCompat
import de.tbuck.satchel.MainActivity
import de.tbuck.satchel.R
import org.json.JSONObject

/**
 * Localized strings persisted by Rust's `set_ui_strings` command.
 *
 * FCM, WorkManager and the foreground sync service may run in a headless
 * process with no WebView. Generated catalogue defaults follow the system
 * locale before the frontend has persisted the user's preference.
 */
object NativeUiStrings {
  const val ARCHIVE = "notification_archive"
  const val COPY_CODE = "notification_copy_code"
  const val READ = "notification_read"
  const val TRASH = "notification_trash"
  const val CHANNEL_NAME = "notification_channel_name"
  const val CHANNEL_DESCRIPTION = "notification_channel_description"
  const val NEW_MESSAGE = "notification_new_message"
  const val SYNCING = "notification_syncing"
  const val REPLY = "notification_reply"
  const val REPLY_PLACEHOLDER = "notification_reply_placeholder"
  const val REPLY_SUBJECT_FALLBACK = "notification_reply_subject_fallback"
  const val REPLY_DRAFT_TITLE = "notification_reply_draft_title"
  const val REPLY_DRAFT_MESSAGE = "notification_reply_draft_message"
  const val REPLY_CHAT_DRAFT_MESSAGE = "notification_reply_chat_draft_message"
  const val REPLY_UNDO = "notification_reply_undo"
  const val REPLY_UNDONE_MESSAGE = "notification_reply_undone_message"
  const val REPLY_OUTBOX_TITLE = "notification_reply_outbox_title"
  const val REPLY_OUTBOX_MESSAGE = "notification_reply_outbox_message"
  const val REPLY_UNKNOWN_TITLE = "notification_reply_unknown_title"
  const val REPLY_UNKNOWN_MESSAGE = "notification_reply_unknown_message"
  const val SUMMARY = "notification_summary"
  const val BACKGROUND_SYNC_CHANNEL = "notification_background_sync_channel"
  const val BACKGROUND_SYNC_DESCRIPTION = "notification_background_sync_description"
  const val BACKGROUND_SYNC_TEXT = "notification_background_sync_text"
  const val ACTION_FAILED_TITLE = "notification_action_failed_title"
  const val ACTION_NOT_APPLIED_MESSAGE = "notification_action_not_applied_message"
  const val CALENDAR_CHANNEL_NAME = "notification_calendar_channel_name"

  private const val PREFERENCES = "satchel.ui-strings"
  private const val STRINGS = "strings"
  private const val FOLLOW_SYSTEM_LOCALE = "follow_system_locale"

  private val defaults = NativeUiDefaults.forSystemLocale()

  fun get(context: Context, key: String): String {
    val fallback = defaults[key] ?: key
    val json = context.getSharedPreferences(PREFERENCES, Context.MODE_PRIVATE)
      .getString(STRINGS, null)
      ?: return fallback
    return runCatching {
      val values = JSONObject(json)
      if (values.optBoolean(FOLLOW_SYSTEM_LOCALE, false)) fallback
      else values.optString(key, fallback)
    }
      .getOrDefault(fallback)
      .ifBlank { fallback }
  }

  fun format(context: Context, key: String, parameter: String, value: String): String =
    get(context, key).replace("{$parameter}", value)
}

object SatchelNotifications {
  /** Historical id; renaming would leave the user's channel settings on an orphan. */
  const val CHANNEL_ID = "relay_mail"
  /** Stacks a morning's mail instead of listing every message separately. */
  const val GROUP_KEY = "satchel.mail.incoming"
  const val EXTRA_THREAD_ID = "satchel.threadId"
  const val EXTRA_EVENT_ID = "satchel.eventId"
  const val EXTRA_ACTION_ID = "satchel.actionId"
  const val EXTRA_ACCOUNT_ID = "satchel.accountId"
  const val EXTRA_ACCOUNT_LABEL = "satchel.accountLabel"
  const val EXTRA_SENDER = "satchel.sender"
  const val EXTRA_SUBJECT = "satchel.subject"
  const val ACTION_ARCHIVE = "satchel.archive"
  const val ACTION_COPY_OTP = "satchel.copy_otp"
  const val ACTION_READ = "satchel.read"
  const val ACTION_TRASH = "satchel.trash"
  const val ACTION_REPLY = "satchel.reply"
  const val EXTRA_OTP_CODE = "satchel.otpCode"
  const val EXTRA_OTP_ARCHIVE_ON_COPY = "satchel.otpArchiveOnCopy"
  const val EXTRA_REPLY_TARGET = "satchel.replyTarget"
  const val EXTRA_REPLY_CHAT = "satchel.replyChat"
  const val EXTRA_REPLY_ENCRYPTED = "satchel.replyEncrypted"
  const val EXTRA_REPLY_ID = "satchel.replyId"
  const val KEY_REPLY_TEXT = "satchel.replyText"
  /** `BannerReply` values from `commands/notification_reply.rs`. */
  const val REPLY_DIRECT = "direct"
  const val REPLY_CHAT = "chat"
  const val REPLY_CHAT_ENCRYPTED = "chat_encrypted"
  const val REPLY_COMPOSER = "composer"
  const val REPLY_CHAT_COMPOSER = "chat_composer"
  const val REPLY_NONE = "none"

  /**
   * Why a mail was not put on screen. Matches `reason::PERMISSION_DENIED` in
   * `commands/notifications.rs`, which is also what macOS reports for the same
   * refusal, so the Diagnose page has one code for it rather than two.
   */
  const val REASON_PERMISSION_DENIED = "permission_denied"

  fun ensureChannel(context: Context) {
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
      context.getSystemService(NotificationManager::class.java).createNotificationChannel(
        NotificationChannel(
          CHANNEL_ID,
          NativeUiStrings.get(context, NativeUiStrings.CHANNEL_NAME),
          NotificationManager.IMPORTANCE_DEFAULT,
        ).apply {
          description = NativeUiStrings.get(context, NativeUiStrings.CHANNEL_DESCRIPTION)
          enableVibration(true)
        },
      )
    }
  }

  /**
   * Hands one mail to the notification manager.
   *
   * Returns `null` when it was posted, or a reason code when Android never
   * showed it. A silent `Unit` return made the caller record a delivery for a
   * notification the user could not have seen.
   */
  fun showMail(
    context: Context,
    eventId: String,
    threadId: String?,
    accountId: String,
    accountLabel: String,
    sender: String,
    subject: String,
    preview: String,
    sound: Boolean,
    reply: String = REPLY_COMPOSER,
    replyTarget: String? = null,
    otpCode: String? = null,
    otpArchiveOnCopy: Boolean = true,
    avatar: String? = null,
  ): String? {
    ensureChannel(context)
    if (Build.VERSION.SDK_INT >= 33 && ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) return REASON_PERMISSION_DENIED
    val manager = NotificationManagerCompat.from(context)
    if (!manager.areNotificationsEnabled() ||
      manager.getNotificationChannel(CHANNEL_ID)?.importance == NotificationManager.IMPORTANCE_NONE
    ) return REASON_PERMISSION_DENIED
    val safeAccountId = accountId.trim().take(512).ifEmpty { "default" }
    val safeAccountLabel = accountLabel.trim().take(128).ifEmpty { "Satchel" }
    val safeSender = sender.trim().take(128).ifEmpty { "Satchel" }
    val safeSubject = subject.trim().take(512).ifEmpty {
      NativeUiStrings.get(context, NativeUiStrings.NEW_MESSAGE)
    }
    val safePreview = preview.trim().take(1024)
    val expandedText = listOf(safeSubject, safePreview).filter(String::isNotEmpty).joinToString("\n")
    val groupKey = groupKey(safeAccountId)
    val intent = Intent(context, MainActivity::class.java).apply {
      flags = Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP
      data = notificationUri("open", eventId)
      putExtra(EXTRA_EVENT_ID, eventId)
      threadId?.takeIf { it.isNotBlank() && it.length <= 512 }?.let { putExtra(EXTRA_THREAD_ID, it) }
    }
    val id = eventId.hashCode() and Int.MAX_VALUE
    val pendingIntent = PendingIntent.getActivity(context, id, intent, PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE)
    val notification = NotificationCompat.Builder(context, CHANNEL_ID)
      .setSmallIcon(R.drawable.ic_notification)
      .setContentTitle(safeSender)
      .setContentText(safeSubject)
      .setSubText(safeAccountLabel)
      .setLargeIcon(avatarBitmap(avatar))
      .setStyle(
        NotificationCompat.BigTextStyle()
          .setBigContentTitle(safeSender)
          .bigText(expandedText),
      )
      .setContentIntent(pendingIntent)
      .setAutoCancel(true)
      // Delivery acknowledgement and the Android notification manager are
      // separate durable systems. Replaying an unacknowledged message updates
      // the same id without sounding or vibrating a second time.
      .setOnlyAlertOnce(true)
      .setCategory(NotificationCompat.CATEGORY_EMAIL)
      .setPriority(NotificationCompat.PRIORITY_DEFAULT)
      .setGroup(groupKey)
      .setGroupAlertBehavior(NotificationCompat.GROUP_ALERT_CHILDREN)
      .setSilent(!sound)
      .addExtras(Bundle().apply {
        threadId?.let { putString(EXTRA_THREAD_ID, it) }
        putString(EXTRA_ACCOUNT_ID, safeAccountId)
        putString(EXTRA_ACCOUNT_LABEL, safeAccountLabel)
        putString(EXTRA_SENDER, safeSender)
        putString(EXTRA_SUBJECT, safeSubject)
      })
    val cleanOtp = otpCode?.trim()?.takeIf { it.isNotEmpty() && it.length <= 32 }
    if (cleanOtp != null && threadId != null) {
      notification.addAction(
        R.drawable.ic_notification,
        NativeUiStrings.get(context, NativeUiStrings.COPY_CODE),
        copyOtpActionIntent(context, eventId, threadId, cleanOtp, otpArchiveOnCopy),
      )
    }
    if (threadId != null) {
      notification
        .addAction(R.drawable.ic_notification, NativeUiStrings.get(context, NativeUiStrings.ARCHIVE), backgroundActionIntent(context, eventId, threadId, ACTION_ARCHIVE))
        .addAction(R.drawable.ic_notification, NativeUiStrings.get(context, NativeUiStrings.READ), backgroundActionIntent(context, eventId, threadId, ACTION_READ))
      val encrypted = reply == REPLY_CHAT_ENCRYPTED
      val chat = encrypted || reply == REPLY_CHAT || reply == REPLY_CHAT_COMPOSER
      // Mail is answered after a tap opens it; Delete is what it lacks without
      // opening. A chat line keeps Reply, as messengers do.
      if (cleanOtp == null && !chat) {
        notification.addAction(R.drawable.ic_notification, NativeUiStrings.get(context, NativeUiStrings.TRASH), backgroundActionIntent(context, eventId, threadId, ACTION_TRASH))
      } else if (cleanOtp == null) {
        val inline = (reply == REPLY_DIRECT || reply == REPLY_CHAT || encrypted) &&
          NotificationReplyScheduler.supported
        if (inline && !replyTarget.isNullOrBlank()) {
          notification.addAction(
            inlineReplyAction(context, eventId, threadId, safeAccountId, replyTarget, chat, encrypted),
          )
        } else if (reply != REPLY_NONE) {
          notification.addAction(R.drawable.ic_notification, NativeUiStrings.get(context, NativeUiStrings.REPLY), replyActionIntent(context, eventId, threadId, chat))
        }
      }
    }
    // The message id is the notification tag. Unlike a 32-bit hash, this
    // cannot make two different messages overwrite one another.
    manager.notify(eventId, 0, notification.build())
    updateGroupSummary(context, safeAccountId, safeAccountLabel)
    return null
  }

  /** The banner once a reply was typed: the text, and no second chance to submit it. */
  fun showReplying(context: Context, eventId: String, text: String?, undoReplyId: String? = null) {
    val manager = context.getSystemService(NotificationManager::class.java)
    val posted = manager.activeNotifications
      .firstOrNull { it.mailEventId() == eventId }?.notification ?: return
    val kept = Bundle().apply {
      for (key in listOf(EXTRA_THREAD_ID, EXTRA_ACCOUNT_ID, EXTRA_ACCOUNT_LABEL, EXTRA_SENDER, EXTRA_SUBJECT)) {
        posted.extras.getString(key)?.let { putString(key, it) }
      }
    }
    val builder = NotificationCompat.Builder(context, CHANNEL_ID)
      .setSmallIcon(R.drawable.ic_notification)
      .setContentTitle(kept.getString(EXTRA_SENDER))
      .setContentText(kept.getString(EXTRA_SUBJECT))
      .setSubText(kept.getString(EXTRA_ACCOUNT_LABEL))
      .setLargeIcon(posted.getLargeIcon())
      .setContentIntent(posted.contentIntent)
      .setAutoCancel(true)
      .setOnlyAlertOnce(true)
      .setSilent(true)
      .setCategory(NotificationCompat.CATEGORY_EMAIL)
      .setGroup(posted.group)
      .setGroupAlertBehavior(NotificationCompat.GROUP_ALERT_CHILDREN)
      .addExtras(kept)
    if (text != null) builder.setRemoteInputHistory(arrayOf<CharSequence>(text))
    if (undoReplyId != null) {
      val undo = Intent(context, NotificationActionReceiver::class.java).apply {
        action = NotificationActionReceiver.ACTION_NOTIFICATION_REPLY_UNDO
        data = notificationUri("undo-reply", eventId)
        putExtra(EXTRA_REPLY_ID, undoReplyId)
      }
      builder.addAction(
        R.drawable.ic_notification,
        NativeUiStrings.get(context, NativeUiStrings.REPLY_UNDO),
        PendingIntent.getBroadcast(
          context,
          "$eventId:undo-reply".hashCode() and Int.MAX_VALUE,
          undo,
          PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        ),
      )
    }
    manager.notify(eventId, 0, builder.build())
  }

  fun dismissThreads(context: Context, threadIds: Collection<String>) {
    val wanted = threadIds.map(String::trim).filter(String::isNotEmpty).toSet()
    if (wanted.isEmpty()) return
    val manager = context.getSystemService(NotificationManager::class.java)
    val affectedAccounts = linkedMapOf<String, String>()
    for (entry in manager.activeNotifications.toList()) {
      val notificationThreadId = entry.notification.extras.getString(EXTRA_THREAD_ID)
        ?: entry.notification.extras.getString("threadId")
      if (notificationThreadId in wanted) {
        val accountId = entry.notification.extras.getString(EXTRA_ACCOUNT_ID)
        val accountLabel = entry.notification.extras.getString(EXTRA_ACCOUNT_LABEL)
        if (accountId != null && accountLabel != null) affectedAccounts[accountId] = accountLabel
        manager.cancel(entry.tag, entry.id)
      }
    }
    for ((accountId, accountLabel) in affectedAccounts) {
      updateGroupSummary(context, accountId, accountLabel)
    }
  }

  /** Only child mail alerts have a nonempty event tag and use notification ID 0. */
  private fun StatusBarNotification.mailEventId(): String? {
    val accountId = notification.extras.getString(EXTRA_ACCOUNT_ID) ?: return null
    return tag?.takeIf {
      it.isNotBlank() && id == 0 &&
        notification.channelId == CHANNEL_ID &&
        notification.category == NotificationCompat.CATEGORY_EMAIL &&
        notification.group == groupKey(accountId) &&
        (notification.flags and Notification.FLAG_GROUP_SUMMARY) == 0
    }
  }

  fun activeMailEventIds(context: Context): List<String> =
    context.getSystemService(NotificationManager::class.java).activeNotifications
      .mapNotNull { it.mailEventId() }
      .distinct()

  fun dismissMailEvents(context: Context, eventIds: Collection<String>) {
    val wanted = eventIds.filter(String::isNotBlank).toSet()
    if (wanted.isEmpty()) return
    val manager = context.getSystemService(NotificationManager::class.java)
    val affectedAccounts = linkedMapOf<String, String>()
    for (entry in manager.activeNotifications) {
      val eventId = entry.mailEventId() ?: continue
      if (eventId !in wanted) continue
      val extras = entry.notification.extras
      val accountId = extras.getString(EXTRA_ACCOUNT_ID) ?: continue
      affectedAccounts[accountId] = extras.getString(EXTRA_ACCOUNT_LABEL) ?: "Satchel"
      manager.cancel(eventId, 0)
    }
    for ((accountId, accountLabel) in affectedAccounts) {
      updateGroupSummary(context, accountId, accountLabel, wanted)
    }
  }

  private fun updateGroupSummary(
    context: Context,
    accountId: String,
    accountLabel: String,
    dismissedEventIds: Set<String> = emptySet(),
  ) {
    val notificationManager = context.getSystemService(NotificationManager::class.java)
    val groupKey = groupKey(accountId)
    val summaryId = summaryId(groupKey)
    val active = notificationManager.activeNotifications
    val children = active.filter { entry ->
      val eventId = entry.mailEventId()
      entry.notification.group == groupKey && eventId != null && eventId !in dismissedEventIds
    }.sortedByDescending { it.postTime }
    val hasSummary = active.any {
      it.tag == null && it.id == summaryId && it.notification.group == groupKey &&
        (it.notification.flags and Notification.FLAG_GROUP_SUMMARY) != 0
    }
    if (children.isEmpty()) {
      if (hasSummary) notificationManager.cancel(summaryId)
      return
    }
    // Canceling a group summary on real Android also cancels its children.
    // Keep an existing summary up to date at one child rather than losing it.
    if (children.size == 1 && !hasSummary) return

    val summaryTitle = NativeUiStrings.format(
      context,
      NativeUiStrings.SUMMARY,
      "count",
      children.size.toString(),
    )
    val inbox = NotificationCompat.InboxStyle()
      .setBigContentTitle(summaryTitle)
      .setSummaryText(accountLabel)
    children.take(5).forEach { child ->
      val sender = child.notification.extras.getString(EXTRA_SENDER).orEmpty()
      val subject = child.notification.extras.getString(EXTRA_SUBJECT).orEmpty()
      inbox.addLine(listOf(sender, subject).filter(String::isNotEmpty).joinToString(" · "))
    }
    val openApp = PendingIntent.getActivity(
      context,
      summaryId,
      Intent(context, MainActivity::class.java).apply {
        flags = Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP
      },
      PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
    )
    val summary = NotificationCompat.Builder(context, CHANNEL_ID)
      .setSmallIcon(R.drawable.ic_notification)
      .setContentTitle(summaryTitle)
      .setContentText(accountLabel)
      .setSubText(accountLabel)
      .setStyle(inbox)
      .setContentIntent(openApp)
      .setAutoCancel(true)
      .setCategory(NotificationCompat.CATEGORY_EMAIL)
      .setPriority(NotificationCompat.PRIORITY_DEFAULT)
      .setGroup(groupKey)
      .setGroupSummary(true)
      .setOnlyAlertOnce(true)
      .setGroupAlertBehavior(NotificationCompat.GROUP_ALERT_CHILDREN)
      .setSilent(true)
      .build()
    notificationManager.notify(summaryId, summary)
  }

  /**
   * The sender's picture, round like the avatars in the app. Rust sends only
   * raster data URLs; anything Android cannot decode posts without one.
   */
  internal fun avatarBitmap(dataUrl: String?): Bitmap? {
    val encoded = dataUrl?.substringAfter(";base64,", "")?.takeIf(String::isNotEmpty) ?: return null
    val source = runCatching {
      val bytes = Base64.decode(encoded, Base64.DEFAULT)
      BitmapFactory.decodeByteArray(bytes, 0, bytes.size)
    }.getOrNull() ?: return null
    val size = minOf(source.width, source.height)
    if (size <= 0) return null
    val round = Bitmap.createBitmap(size, size, Bitmap.Config.ARGB_8888)
    val shader = BitmapShader(source, Shader.TileMode.CLAMP, Shader.TileMode.CLAMP).apply {
      setLocalMatrix(Matrix().apply {
        setTranslate(-(source.width - size) / 2f, -(source.height - size) / 2f)
      })
    }
    Canvas(round).drawCircle(size / 2f, size / 2f, size / 2f, Paint(Paint.ANTI_ALIAS_FLAG).apply { this.shader = shader })
    return round
  }

  private fun groupKey(accountId: String): String = "$GROUP_KEY.$accountId"

  private fun summaryId(groupKey: String): Int = "summary:$groupKey".hashCode() and Int.MAX_VALUE

  private fun copyOtpActionIntent(
    context: Context,
    eventId: String,
    threadId: String,
    otpCode: String,
    archiveOnCopy: Boolean,
  ): PendingIntent {
    val intent = Intent(context, NotificationActionReceiver::class.java).apply {
      action = NotificationActionReceiver.ACTION_NOTIFICATION_ACTION
      data = notificationUri(ACTION_COPY_OTP, eventId)
      putExtra(EXTRA_EVENT_ID, eventId)
      putExtra(EXTRA_THREAD_ID, threadId)
      putExtra(EXTRA_ACTION_ID, ACTION_COPY_OTP)
      putExtra(EXTRA_OTP_CODE, otpCode)
      putExtra(EXTRA_OTP_ARCHIVE_ON_COPY, archiveOnCopy)
    }
    return PendingIntent.getBroadcast(
      context,
      "$eventId:$ACTION_COPY_OTP".hashCode() and Int.MAX_VALUE,
      intent,
      PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
    )
  }

  private fun backgroundActionIntent(context: Context, eventId: String, threadId: String, actionId: String): PendingIntent {
    require(actionId == ACTION_ARCHIVE || actionId == ACTION_READ || actionId == ACTION_TRASH)
    val intent = Intent(context, NotificationActionReceiver::class.java).apply {
      action = NotificationActionReceiver.ACTION_NOTIFICATION_ACTION
      data = notificationUri(actionId, eventId)
      putExtra(EXTRA_EVENT_ID, eventId)
      putExtra(EXTRA_THREAD_ID, threadId)
      putExtra(EXTRA_ACTION_ID, actionId)
    }
    return PendingIntent.getBroadcast(
      context,
      "$eventId:$actionId".hashCode() and Int.MAX_VALUE,
      intent,
      PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
    )
  }

  private fun replyActionIntent(context: Context, eventId: String, threadId: String, chat: Boolean): PendingIntent {
    val intent = Intent(context, MainActivity::class.java).apply {
      flags = Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP
      data = notificationUri(ACTION_REPLY, eventId)
      putExtra(EXTRA_EVENT_ID, eventId)
      putExtra(EXTRA_THREAD_ID, threadId)
      putExtra(EXTRA_ACTION_ID, ACTION_REPLY)
      putExtra(EXTRA_REPLY_CHAT, chat)
    }
    return PendingIntent.getActivity(
      context,
      "$eventId:$ACTION_REPLY".hashCode() and Int.MAX_VALUE,
      intent,
      PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
    )
  }

  private fun inlineReplyAction(
    context: Context,
    eventId: String,
    threadId: String,
    accountId: String,
    replyTarget: String,
    chat: Boolean,
    encrypted: Boolean,
  ): NotificationCompat.Action {
    val intent = Intent(context, NotificationActionReceiver::class.java).apply {
      action = NotificationActionReceiver.ACTION_NOTIFICATION_REPLY
      data = notificationUri("inline-reply", eventId)
      putExtra(EXTRA_EVENT_ID, eventId)
      putExtra(EXTRA_THREAD_ID, threadId)
      putExtra(EXTRA_ACCOUNT_ID, accountId)
      putExtra(EXTRA_REPLY_TARGET, replyTarget)
      putExtra(EXTRA_REPLY_CHAT, chat)
      putExtra(EXTRA_REPLY_ENCRYPTED, encrypted)
    }
    // The system writes the typed text into the intent, so it has to be
    // mutable; it names our own unexported receiver.
    val mutable = if (Build.VERSION.SDK_INT >= 31) PendingIntent.FLAG_MUTABLE else 0
    val pending = PendingIntent.getBroadcast(
      context,
      "$eventId:inline-reply".hashCode() and Int.MAX_VALUE,
      intent,
      PendingIntent.FLAG_UPDATE_CURRENT or mutable,
    )
    return NotificationCompat.Action.Builder(
      R.drawable.ic_notification,
      NativeUiStrings.get(context, NativeUiStrings.REPLY),
      pending,
    )
      .addRemoteInput(
        RemoteInput.Builder(KEY_REPLY_TEXT)
          .setLabel(NativeUiStrings.get(context, NativeUiStrings.REPLY_PLACEHOLDER))
          .build(),
      )
      .setSemanticAction(NotificationCompat.Action.SEMANTIC_ACTION_REPLY)
      .setAllowGeneratedReplies(false)
      .setShowsUserInterface(false)
      // Sending mail from a locked screen asks for the unlock first.
      .setAuthenticationRequired(true)
      .build()
  }

  private fun notificationUri(operation: String, eventId: String): Uri = Uri.Builder()
    .scheme("satchel-notification")
    .authority(operation)
    .appendPath(eventId)
    .build()

}

/**
 * A receiver is the only component a notification action starts directly.
 * WorkManager owns the durable mutation, so process death or a temporarily
 * unavailable provider cannot lose the user's tap.
 */
class NotificationActionReceiver : BroadcastReceiver() {
  override fun onReceive(context: Context, intent: Intent) {
    if (intent.action == ACTION_NOTIFICATION_REPLY) {
      NotificationReplyIntake.accept(context, intent)
      return
    }
    if (intent.action == ACTION_NOTIFICATION_REPLY_UNDO) {
      intent.getStringExtra(SatchelNotifications.EXTRA_REPLY_ID)
        ?.let { NotificationReplyScheduler.undo(context, it) }
      return
    }
    if (intent.action != ACTION_NOTIFICATION_ACTION) return
    val actionId = intent.getStringExtra(SatchelNotifications.EXTRA_ACTION_ID)
    if (actionId == SatchelNotifications.ACTION_COPY_OTP) {
      val otpCode = intent.getStringExtra(SatchelNotifications.EXTRA_OTP_CODE)
        ?.trim()
        ?.takeIf { it.isNotEmpty() && it.length <= 32 }
        ?: return
      val clipboard = context.getSystemService(ClipboardManager::class.java)
      val clip = ClipData.newPlainText("Satchel OTP", otpCode).apply {
        if (Build.VERSION.SDK_INT >= 33) {
          description.extras = PersistableBundle().apply {
            putBoolean(ClipDescription.EXTRA_IS_SENSITIVE, true)
          }
        }
      }
      clipboard?.setPrimaryClip(clip)
      val threadId = intent.getStringExtra(SatchelNotifications.EXTRA_THREAD_ID)
        ?.trim()
        ?.takeIf { it.isNotEmpty() && it.length <= 512 }
      val eventId = intent.getStringExtra(SatchelNotifications.EXTRA_EVENT_ID)
        ?.trim()
        ?.takeIf { it.isNotEmpty() && it.length <= 512 }
      if (threadId != null) {
        SatchelNotifications.dismissThreads(context, listOf(threadId))
        if (eventId != null && intent.getBooleanExtra(SatchelNotifications.EXTRA_OTP_ARCHIVE_ON_COPY, true)) {
          NotificationActionWorkScheduler.enqueue(context, eventId, threadId, SatchelNotifications.ACTION_ARCHIVE)
        }
      }
      return
    }
    if (actionId != SatchelNotifications.ACTION_ARCHIVE && actionId != SatchelNotifications.ACTION_READ &&
      actionId != SatchelNotifications.ACTION_TRASH
    ) return
    val threadId = intent.getStringExtra(SatchelNotifications.EXTRA_THREAD_ID)
      ?.trim()
      ?.takeIf { it.isNotEmpty() && it.length <= 512 }
      ?: return
    val eventId = intent.getStringExtra(SatchelNotifications.EXTRA_EVENT_ID)
      ?.trim()
      ?.takeIf { it.isNotEmpty() && it.length <= 512 }
      ?: return

    SatchelNotifications.dismissThreads(context, listOf(threadId))
    NotificationActionWorkScheduler.enqueue(context, eventId, threadId, actionId)
  }

  companion object {
    const val ACTION_NOTIFICATION_ACTION = "de.tbuck.satchel.NOTIFICATION_ACTION"
    const val ACTION_NOTIFICATION_REPLY = "de.tbuck.satchel.NOTIFICATION_REPLY"
    const val ACTION_NOTIFICATION_REPLY_UNDO = "de.tbuck.satchel.NOTIFICATION_REPLY_UNDO"
  }
}


object PendingNavigation {
  data class PendingNotification(
    val threadId: String?,
    val actionId: String?,
    val messageId: String? = null,
    val chat: Boolean = false,
    val calendarEventId: String? = null,
    val startsAt: String? = null,
  )

  private const val preferencesName = "satchel.notification-navigation"
  private const val threadIdKey = "threadId"
  private const val actionIdKey = "actionId"
  private const val messageIdKey = "messageId"
  private const val chatKey = "chat"
  private const val calendarEventIdKey = "calendarEventId"
  private const val startsAtKey = "startsAt"
  private var inMemory: PendingNotification? = null

  @Synchronized
  fun capture(context: Context, intent: Intent?) {
    fun extra(name: String) = intent?.getStringExtra(name)?.trim()?.takeIf { it.isNotEmpty() && it.length <= 512 }
    val threadId = extra(SatchelNotifications.EXTRA_THREAD_ID)
    val calendarEventId = extra(CalendarReminders.EXTRA_EVENT_ID)
    if (threadId == null && calendarEventId == null) return
    val actionId = extra(SatchelNotifications.EXTRA_ACTION_ID)
      ?.takeIf { it in setOf(SatchelNotifications.ACTION_ARCHIVE, SatchelNotifications.ACTION_READ, SatchelNotifications.ACTION_REPLY) }
    val messageId = extra(SatchelNotifications.EXTRA_EVENT_ID)
    val chat = intent?.getBooleanExtra(SatchelNotifications.EXTRA_REPLY_CHAT, false) ?: false
    val startsAt = extra(CalendarReminders.EXTRA_STARTS_AT)
    val pending = PendingNotification(threadId, actionId, messageId, chat, calendarEventId, startsAt)
    inMemory = pending
    // These are opaque navigation ids, not secrets. Keeping them in
    // their own tiny preference avoids doing Android Keystore I/O on the main
    // thread while the Activity is being brought to the foreground.
    runCatching {
      context.getSharedPreferences(preferencesName, Context.MODE_PRIVATE)
        .edit()
        .putString(threadIdKey, threadId)
        .putString(calendarEventIdKey, calendarEventId)
        .putString(startsAtKey, startsAt)
        .apply {
          if (actionId == null) remove(actionIdKey) else putString(actionIdKey, actionId)
          if (messageId == null) remove(messageIdKey) else putString(messageIdKey, messageId)
          putBoolean(chatKey, chat)
        }
        .commit()
    }
  }

  fun clearIntent(intent: Intent?) {
    intent?.removeExtra(SatchelNotifications.EXTRA_THREAD_ID)
    intent?.removeExtra(SatchelNotifications.EXTRA_ACTION_ID)
    intent?.removeExtra(SatchelNotifications.EXTRA_EVENT_ID)
    intent?.removeExtra(SatchelNotifications.EXTRA_REPLY_CHAT)
    intent?.removeExtra(CalendarReminders.EXTRA_EVENT_ID)
    intent?.removeExtra(CalendarReminders.EXTRA_STARTS_AT)
  }

  @Synchronized
  fun consume(context: Context): PendingNotification {
    val preferences = context.getSharedPreferences(preferencesName, Context.MODE_PRIVATE)
    val persisted = PendingNotification(
      preferences.getString(threadIdKey, null),
      preferences.getString(actionIdKey, null),
      preferences.getString(messageIdKey, null),
      preferences.getBoolean(chatKey, false),
      preferences.getString(calendarEventIdKey, null),
      preferences.getString(startsAtKey, null),
    )
    val pending = inMemory ?: persisted
    inMemory = null
    runCatching {
      preferences.edit().clear().commit()
    }
    return pending
  }
}
