"""Replay bridge replies through the native case labels without creating GUI windows."""
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile

root = Path(__file__).resolve().parent.parent
read = lambda p: (root / p).read_text(encoding="utf-8")
source = read("crates/bridge/src/lib.rs").split("#[cfg(test)]\nmod tests")[0]
emitted = set(re.findall(r'"t"\s*:\s*"([a-z_]+)"', source))
swift = read("macos/Sources/Familiar/Session.swift").split('switch o["t"].string {',1)[1].split('\n            default:',1)[0]
windows = read("windows/Familiar/Session.cs").split('switch (o.Str("t"))',1)[1].split('\n    private ',1)[0]
view = read("windows/Familiar/SessionView.cs")
cases = lambda code: set(re.findall(r'(?:case|or) "([a-z_]+)"', code))
# The macOS app hosts its own PTY. Only Windows receives PTY bytes via the bridge.
ignored = {"agent_output", "agent_exited"}
for name, known in [("Swift", cases(swift) | ignored), ("C#", cases(windows))]:
    if emitted - known:
        raise SystemExit(f"{name} misses {sorted(emitted-known)}")
forwarded = set()
for labels, body in re.findall(r'((?:case "[a-z_]+")(?:\s+or "[a-z_]+")*):([^:]*?)break;', windows):
    if 'ToView(o)' in body:
        forwarded.update(cases(labels))
if forwarded - cases(view):
    raise SystemExit(f"SessionView misses {sorted(forwarded-cases(view))}")

fixture = root / "packaging/bridge-replies.json"
records = json.loads(fixture.read_text())
if {r["t"] for r in records["outputs"]} != emitted:
    raise SystemExit("Update bridge-replies.json to cover the emitted tags")

# Keep the exact switch patterns. Replace the UI side effects with a counter.
if len(sys.argv) > 1:
    with tempfile.TemporaryDirectory() as folder:
        if sys.argv[1] == "swift":
            labels = re.findall(r'^            (case "[a-z_]+"[^:]*:)', swift, re.M)
            program = Path(folder) / "main.swift"
            program.write_text('''import Foundation
let data = try Data(contentsOf: URL(fileURLWithPath: CommandLine.arguments[1]))
let records = try JSONSerialization.jsonObject(with: data) as! [String:Any]
for event in records["outputs"] as! [[String:Any]] {
 switch event["t"] as! String {
''' + '\n'.join(label + ' break' for label in labels) + '''
 case "agent_output", "agent_exited": continue
 default: fatalError("missing Swift case")
 }
}
''')
            subprocess.run(["swift", program, fixture], check=True)
        elif sys.argv[1] == "windows":
            labels = re.findall(r'case "[a-z_]+"(?:\s+or "[a-z_]+")*:', windows)
            program = Path(folder) / "Dispatch.cs"
            program.write_text('''using System.Text.Json;
using var doc = JsonDocument.Parse(File.ReadAllText(args[0]));
foreach (var e in doc.RootElement.GetProperty("outputs").EnumerateArray()) {
 switch (e.GetProperty("t").GetString()) {
''' + '\n'.join(label + ' break;' for label in labels) + '''
 default: throw new Exception("missing C# case");
 }
}
''')
            major = int(subprocess.check_output(["dotnet", "--version"]).split(b".")[0])
            project = Path(folder) / "Dispatch.csproj"
            project.write_text(f"""<Project Sdk="Microsoft.NET.Sdk">
<PropertyGroup><TargetFramework>net{major}.0</TargetFramework>
<ImplicitUsings>enable</ImplicitUsings><OutputType>Exe</OutputType></PropertyGroup>
</Project>""")
            subprocess.run(["dotnet", "run", "--project", project, "--", fixture], check=True)
print(f"Checked {len(emitted)} bridge tags")
