# Android-оболочка (`webapp/src-tauri`)

Debug-APK собирается с Firebase-кредами и без них:

    cd webapp && pnpm tauri android build --debug --apk --target aarch64

(то же — `make android-build` из корня репозитория).

## `google-services.json`

- Положить сюда: `webapp/src-tauri/gen/android/app/google-services.json`.
  Файл в `.gitignore` — не коммитить.
- Если файл есть, `gen/android/app/build.gradle.kts` подключает Gradle-плагин
  `com.google.gms.google-services` (`4.6.0`, classpath в `gen/android/build.gradle.kts`).
  Без файла плагин не применяется: APK собирается, `get_token` отклоняется с
  `Firebase not configured`.
- `client_info.android_client_info.package_name` в файле — `ru.vasiavoron.tutor`.
- Оба `build.gradle.kts` закоммичены; правки переживают обычные сборки. Повторный
  `tauri android init` перегенерирует их — после него эти две правки нужно внести заново.