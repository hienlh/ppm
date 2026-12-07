try {
  $p = Start-Process -FilePath %%EXE%% -Verb RunAs -WindowStyle Hidden -Wait -PassThru -ArgumentList %%ARGS%%
  exit $p.ExitCode
} catch { exit %%EXIT_ELEVATION_REFUSED%% }
