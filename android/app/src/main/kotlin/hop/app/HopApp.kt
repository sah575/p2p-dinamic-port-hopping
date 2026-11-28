package hop.app

import android.app.Application

class HopApp : Application() {
    /** Çekirdek ilk kullanımda açılır (testlerde uygulama sınıfı da çalışır). */
    val hop: Hop by lazy { Hop(this) }

    override fun onCreate() {
        super.onCreate()
        Notifier.channels(this)
        // Ekran önde mi: öndeyken mesaj bildirimi gösterilmez.
        androidx.lifecycle.ProcessLifecycleOwner.get().lifecycle.addObserver(
            object : androidx.lifecycle.DefaultLifecycleObserver {
                override fun onStart(owner: androidx.lifecycle.LifecycleOwner) { hop.foreground = true }
                override fun onStop(owner: androidx.lifecycle.LifecycleOwner) { hop.foreground = false }
            },
        )
    }
}
