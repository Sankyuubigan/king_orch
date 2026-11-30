package com.kingorch.app

import android.graphics.Color
import android.os.Bundle
import android.view.View
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat

class MainActivity : TauriActivity() {
  override fun onCreate(savedInstanceState: Bundle?) {
    // M1 (PRP Android-gateway): нативный Edge-to-Edge. CSS env(safe-area-inset-*)
    // на WebView < M144 возвращает 0px — часы/батарея перекрывают шапку, а системные
    // кнопки навигации и клавиатура — композер. Ставим тёмные бары и padding руками.
    enableEdgeToEdge(
      statusBarStyle = SystemBarStyle.dark(Color.parseColor("#121212")),
      navigationBarStyle = SystemBarStyle.dark(Color.parseColor("#121212")),
    )
    super.onCreate(savedInstanceState)
    val root: View = findViewById(android.R.id.content)
    root.setBackgroundColor(Color.parseColor("#121212"))
    ViewCompat.setOnApplyWindowInsetsListener(root) { v, insets ->
      val sys = insets.getInsets(
        WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout()
      )
      val ime = insets.getInsets(WindowInsetsCompat.Type.ime())
      v.setPadding(sys.left, sys.top, sys.right, maxOf(sys.bottom, ime.bottom))
      WindowInsetsCompat.CONSUMED
    }
  }
}
