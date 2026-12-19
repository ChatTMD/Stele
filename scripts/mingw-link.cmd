@echo off
"%STELE_LLVM_LINKER%" "%STELE_MINGW_LIB%\crt2.o" "%STELE_MINGW_LIB%\crtbegin.o" %* "%STELE_MINGW_LIB%\crtend.o"
exit /b %ERRORLEVEL%
