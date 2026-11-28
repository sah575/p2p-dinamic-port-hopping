package hop.app

import android.app.Application

class HopApp : Application() {
    /** Çekirdek ilk kullanımda açılır (testlerde uygulama sınıfı da çalışır). */
    val hop: Hop by lazy { Hop(this) }
}
