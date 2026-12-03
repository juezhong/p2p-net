; p2p-net NSIS installer messages (ticket 061, SPEC §18.8.1).
;
; Included by installer.nsi after the MUI language files, so every language
; listed in `tauri.conf.json > bundle > windows > nsis > languages` is loaded.
; Keep this list in sync with that configuration.

LangString p2pnetDirEmpty ${LANG_SIMPCHINESE} \
  "请选择一个安装目录。"
LangString p2pnetDirEmpty ${LANG_ENGLISH} \
  "Please choose an installation directory."

LangString p2pnetDirNotAbsolute ${LANG_SIMPCHINESE} \
  "请输入完整的本地绝对路径（例如 D:\Apps\p2p-net）。"
LangString p2pnetDirNotAbsolute ${LANG_ENGLISH} \
  "Enter a full local absolute path, for example D:\Apps\p2p-net."

LangString p2pnetDirRoot ${LANG_SIMPCHINESE} \
  "不能把应用安装到盘符根目录。请选择一个子目录。"
LangString p2pnetDirRoot ${LANG_ENGLISH} \
  "The application cannot be installed at a drive root. Choose a subdirectory."

LangString p2pnetDirUnc ${LANG_SIMPCHINESE} \
  "不支持把应用安装到 UNC 网络路径（\\server\share）。请选择本地目录。"
LangString p2pnetDirUnc ${LANG_ENGLISH} \
  "Installing to a UNC network path (\\server\share) is not supported. Choose a local directory."

LangString p2pnetDirProtected ${LANG_SIMPCHINESE} \
  "不能把应用安装到 Windows、Program Files 或 ProgramData 等受保护的系统目录。请选择其他目录。"
LangString p2pnetDirProtected ${LANG_ENGLISH} \
  "The application cannot be installed under a protected system location such as Windows, Program Files or ProgramData. Choose another directory."

LangString p2pnetDirNotWritable ${LANG_SIMPCHINESE} \
  "当前用户无法写入该目录。请选择有写入权限的目录。"
LangString p2pnetDirNotWritable ${LANG_ENGLISH} \
  "The current user cannot write to this directory. Choose a directory you can write to."
