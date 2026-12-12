$env:Path = "C:\Users\ppm\.bun\bin;" + $env:Path
Remove-Item C:\Users\ppm\p89g2\standin.log, C:\Users\ppm\p89g2\token.txt -ErrorAction SilentlyContinue
& C:\Users\ppm\p89g2\drive-bom.ps1
