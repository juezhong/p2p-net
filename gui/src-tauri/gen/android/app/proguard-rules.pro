# JNI entry points (SPEC §19.2). Native methods and the classes Rust reaches
# by name must keep their names in release builds.
-keepclasseswithmembernames class com.p2pnet.android.** { native <methods>; }
-keep class com.p2pnet.android.MainActivity { *; }
-keep class com.p2pnet.android.P2pVpnService { *; }

# Add project specific ProGuard rules here.
# You can control the set of applied configuration files using the
# proguardFiles setting in build.gradle.
#
# For more details, see
#   http://developer.android.com/guide/developing/tools/proguard.html

# If your project uses WebView with JS, uncomment the following
# and specify the fully qualified class name to the JavaScript interface
# class:
#-keepclassmembers class fqcn.of.javascript.interface.for.webview {
#   public *;
#}

# Uncomment this to preserve the line number information for
# debugging stack traces.
#-keepattributes SourceFile,LineNumberTable

# If you keep the line number information, uncomment this to
# hide the original source file name.
#-renamesourcefileattribute SourceFile