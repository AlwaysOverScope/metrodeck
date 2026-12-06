# Preserve all MetroDeck Android native bridge classes and @JavascriptInterface annotations
# under R8 / ProGuard full-mode minification in release APKs.
-keepattributes *Annotation*,JavascriptInterface,Signature,InnerClasses,EnclosingMethod

-keep class dev.metrodeck.app.** { *; }
-keepclassmembers class dev.metrodeck.app.MainActivity$AndroidBridge {
    @android.webkit.JavascriptInterface <methods>;
    public *;
}
-keepclassmembers class * {
    @android.webkit.JavascriptInterface <methods>;
}
