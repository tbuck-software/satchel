package de.tbuck.satchel.share

import android.app.Activity
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Channel
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin

@InvokeArg
class SharePeekArgs {
  var skip: Array<String> = emptyArray()
}

@InvokeArg
class ShareAckArgs {
  lateinit var token: String
}

@InvokeArg
class ShareEventHandlerArgs {
  lateinit var handler: Channel
}

/**
 * Android half of `commands::share_target`. MainActivity stages the intent;
 * this plugin only tells Rust a share is ready and hands it over once.
 */
@TauriPlugin
class SharePlugin(private val activity: Activity) : Plugin(activity) {
  @Command
  fun setShareEventHandler(invoke: Invoke) {
    val channel = invoke.parseArgs(ShareEventHandlerArgs::class.java).handler
    ShareInbox.setListener { channel.send(JSObject()) }
    invoke.resolve()
  }

  @Command
  fun acknowledgeShare(invoke: Invoke) {
    ShareInbox.acknowledge(activity, invoke.parseArgs(ShareAckArgs::class.java).token)
    invoke.resolve()
  }

  @Command
  fun peekPendingShare(invoke: Invoke) {
    val staged = ShareInbox.peek(invoke.parseArgs(SharePeekArgs::class.java).skip.asList())
    invoke.resolve(if (staged == null) JSObject().put("pending", false) else JSObject(staged.toJson().toString()))
  }
}
