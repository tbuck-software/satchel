package de.tbuck.satchel.background

import android.app.Activity
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.provider.Settings
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Channel
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import org.json.JSONArray

@InvokeArg
class NavigationEventHandlerArgs {
  lateinit var handler: Channel
}

@InvokeArg
class DismissNotificationsArgs {
  var threadIds: Array<String> = emptyArray()
}

@InvokeArg
class DismissMailEventsArgs {
  var eventIds: Array<String> = emptyArray()
}

@InvokeArg
class CalendarReminderArgs {
  lateinit var id: String
  lateinit var title: String
  lateinit var body: String
  lateinit var eventId: String
  lateinit var startsAt: String
  var fireAtMs: Long = 0

  fun reminder() = CalendarReminder(id, fireAtMs, title, body, eventId, startsAt)
}

@InvokeArg
class CalendarReminderPlanArgs {
  var reminders: Array<CalendarReminderArgs> = emptyArray()
  var keep: Array<String> = emptyArray()
}

@InvokeArg
class ShowMailNotificationArgs {
  lateinit var eventId: String
  lateinit var accountId: String
  lateinit var accountLabel: String
  lateinit var sender: String
  lateinit var subject: String
  var threadId: String = ""
  var preview: String = ""
  var sound: Boolean = true
  var reply: String = SatchelNotifications.REPLY_COMPOSER
  var replyTarget: String? = null
  var otpCode: String? = null
  var otpArchiveOnCopy: Boolean = true
  var avatar: String? = null
}

/**
 * Android half of `commands::mobile_notifications`.
 *
 * Nothing here talks to a server: the in-process sync and
 * `BackgroundMailSyncWorker` produce the notifications, this plugin only hands
 * them to the platform and carries a tap back to the frontend.
 */
@TauriPlugin
class MailNotificationPlugin(private val activity: Activity) : Plugin(activity) {
  private var navigationEventHandler: Channel? = null

  @Command
  fun setNavigationEventHandler(invoke: Invoke) {
    val args = invoke.parseArgs(NavigationEventHandlerArgs::class.java)
    navigationEventHandler = args.handler
    invoke.resolve()
  }

  /**
   * Wakes the frontend for a tap that arrives while the app is already running.
   * A focused singleTask Activity gets no resume event, so without this the
   * navigation would sit in [PendingNavigation] until the next cold start.
   *
   * MainActivity captures the extras before calling `super`, and strips them
   * afterwards, so the payload is still readable here.
   */
  override fun onNewIntent(intent: Intent) {
    val target = (intent.getStringExtra(SatchelNotifications.EXTRA_THREAD_ID)
      ?: intent.getStringExtra(CalendarReminders.EXTRA_EVENT_ID))
      ?.trim()
      ?.takeIf { it.isNotEmpty() && it.length <= 512 }
      ?: return
    navigationEventHandler?.send(JSObject().put("threadId", target))
  }

  /** Takes the cold-start navigation exactly once. */
  @Command
  fun consumePendingNotification(invoke: Invoke) {
    try {
      val pending = PendingNavigation.consume(activity)
      invoke.resolve(
        JSObject()
          .put("threadId", pending.threadId)
          .put("actionId", pending.actionId)
          .put("messageId", pending.messageId)
          .put("chat", pending.chat)
          .put("calendarEventId", pending.calendarEventId)
          .put("startsAt", pending.startsAt),
      )
    } catch (error: Exception) {
      invoke.reject("Unable to consume notification navigation")
    }
  }

  @Command
  fun dismissNotifications(invoke: Invoke) {
    try {
      val args = invoke.parseArgs(DismissNotificationsArgs::class.java)
      SatchelNotifications.dismissThreads(activity, args.threadIds.asList())
      invoke.resolve()
    } catch (error: Exception) {
      invoke.reject("Unable to dismiss mail notifications")
    }
  }

  @Command
  fun activeMailNotifications(invoke: Invoke) {
    try {
      val ids = SatchelNotifications.activeMailEventIds(activity)
      invoke.resolve(JSObject().apply { put("eventIds", JSONArray(ids)) })
    } catch (error: Exception) {
      invoke.reject("Unable to list active mail notifications")
    }
  }

  @Command
  fun dismissMailEvents(invoke: Invoke) {
    try {
      val args = invoke.parseArgs(DismissMailEventsArgs::class.java)
      SatchelNotifications.dismissMailEvents(activity, args.eventIds.asList())
      invoke.resolve()
    } catch (error: Exception) {
      invoke.reject("Unable to dismiss mail notifications")
    }
  }

  @Command
  fun showCalendarReminder(invoke: Invoke) {
    try {
      val args = invoke.parseArgs(CalendarReminderArgs::class.java)
      val reason = CalendarReminders.showNow(activity, args.reminder())
      invoke.resolve(
        JSObject().apply {
          put("shown", reason == null)
          if (reason != null) put("reason", reason)
        },
      )
    } catch (error: Exception) {
      invoke.reject(error.message ?: "Unable to show calendar reminder")
    }
  }

  @Command
  fun scheduleCalendarReminders(invoke: Invoke) {
    try {
      val args = invoke.parseArgs(CalendarReminderPlanArgs::class.java)
      val held = CalendarReminders.replace(activity, args.reminders.map { it.reminder() }, args.keep.toSet())
      invoke.resolve(
        JSObject()
          .put("accepted", JSONArray(held.accepted))
          .put("refused", JSONArray(held.refused)),
      )
    } catch (error: Exception) {
      invoke.reject(error.message ?: "Unable to schedule calendar reminders")
    }
  }

  @Command
  fun notificationPermission(invoke: Invoke) {
    invoke.resolve(
      JSObject()
        .put("state", CalendarReminders.permission(activity))
        .put("exactAlarms", CalendarReminders.exactAlarms(activity)),
    )
  }

  /** The "Alarms & reminders" page of this app; its details page where a device has none. */
  @Command
  fun openExactAlarmSettings(invoke: Invoke) {
    val app = Uri.fromParts("package", activity.packageName, null)
    val opened = listOfNotNull(
      Intent(Settings.ACTION_REQUEST_SCHEDULE_EXACT_ALARM, app).takeIf { Build.VERSION.SDK_INT >= Build.VERSION_CODES.S },
      Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, app),
    ).any { runCatching { activity.startActivity(it) }.isSuccess }
    if (opened) invoke.resolve() else invoke.reject("Unable to open exact alarm settings")
  }

  @Command
  fun openNotificationSettings(invoke: Invoke) {
    try {
      val intent = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
        Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
          .putExtra(Settings.EXTRA_APP_PACKAGE, activity.packageName)
      } else {
        Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS)
          .setData(Uri.fromParts("package", activity.packageName, null))
      }
      activity.startActivity(intent)
      invoke.resolve()
    } catch (error: Exception) {
      invoke.reject("Unable to open notification settings")
    }
  }

  @Command
  fun showMailNotification(invoke: Invoke) {
    try {
      val args = invoke.parseArgs(ShowMailNotificationArgs::class.java)
      val reason = SatchelNotifications.showMail(
        activity,
        args.eventId,
        // An absent thread id must stay absent: the quick actions hang off it,
        // and an empty one would archive nothing on tap.
        args.threadId.trim().takeIf { it.isNotEmpty() && it.length <= 512 },
        args.accountId,
        args.accountLabel,
        args.sender,
        args.subject,
        args.preview,
        args.sound,
        args.reply,
        args.replyTarget,
        args.otpCode,
        args.otpArchiveOnCopy,
        args.avatar,
      )
      // A notification Android dropped resolves as well, carrying why. Only a
      // real handover failure rejects, so Rust can tell "not shown" from
      // "could not be handed over" instead of recording both as delivered.
      invoke.resolve(
        JSObject().apply {
          put("shown", reason == null)
          if (reason != null) put("reason", reason)
        },
      )
    } catch (error: Exception) {
      invoke.reject(error.message ?: "Unable to show mail notification")
    }
  }
}
