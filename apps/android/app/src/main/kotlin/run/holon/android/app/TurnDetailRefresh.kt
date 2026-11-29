package run.holon.android.app

import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch

/** Main-thread single flight for the open turn. Stream commits cannot postpone or cancel its read. */
internal class TurnDetailRefresh(private val scope: CoroutineScope) {
    private var job: Job? = null
    private var pending: (suspend () -> Unit)? = null

    fun request(immediate: Boolean = false, refresh: suspend () -> Unit) {
        if (immediate) cancel()
        pending = refresh
        if (job?.isActive == true) return
        job = scope.launch(start = CoroutineStart.LAZY) {
            var pause = if (immediate) 0L else 180L
            while (isActive && pending != null) {
                if (pause > 0) delay(pause)
                val next = pending ?: break
                pending = null
                next()
                // Coalesce checkpoints received while reading into one follow-up read.
                pause = 180L
            }
        }
        job?.start()
    }

    fun cancel() {
        job?.cancel()
        job = null
        pending = null
    }
}
