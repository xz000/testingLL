// Executed by the node worker in Windows PowerShell/.NET Framework.
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Text;
using System.Web.Script.Serialization;

public static class SteamOutputCapture {
    public static int Run(string exe, string arguments, string directory, int timeoutMs, string run, string node) {
        var gate = new object();
        var watch = Stopwatch.StartNew();
        long order = 0;
        using (var stdout = new StreamWriter(Path.Combine(directory,"console.log"),false,new UTF8Encoding(false)))
        using (var stderr = new StreamWriter(Path.Combine(directory,"stderr.log"),false,new UTF8Encoding(false)))
        using (var captured = new StreamWriter(Path.Combine(directory,"output-capture.jsonl"),false,new UTF8Encoding(false)))
        using (var process = new Process()) {
            var json = new JavaScriptSerializer();
            Action<string,string,StreamWriter> record = (stream,line,raw) => {
                if (line == null) return;
                // Capture arrival before taking the writer lock. This is not
                // the SDK's assertion occurrence time; pipe buffering may delay it.
                var utc = DateTime.UtcNow.ToString("o");
                var us = watch.ElapsedTicks * 1000000L / Stopwatch.Frequency;
                lock(gate) {
                    raw.WriteLine(line); raw.Flush();
                    captured.WriteLine(json.Serialize(new Dictionary<string,object> {
                        {"captured_utc",utc},{"capture_mono_us",us},{"capture_order",++order},
                        {"run_id",run},{"node",node},{"stream",stream},{"line",line},
                        {"time_basis","parent_stream_read_callback; not_SDK_occurrence_time"}
                    }));
                    captured.Flush();
                }
            };
            process.StartInfo = new ProcessStartInfo(exe,arguments) {
                WorkingDirectory=directory,UseShellExecute=false,CreateNoWindow=true,
                RedirectStandardOutput=true,RedirectStandardError=true
            };
            process.OutputDataReceived += (s,e) => record("stdout",e.Data,stdout);
            process.ErrorDataReceived += (s,e) => record("stderr",e.Data,stderr);
            process.Start();
            File.WriteAllText(Path.Combine(directory,"pid.txt"),process.Id.ToString());
            process.BeginOutputReadLine();process.BeginErrorReadLine();
            bool done=process.WaitForExit(timeoutMs);
            if (!done) process.Kill();
            process.WaitForExit(); // Drain both async readers before closing files.
            return done ? process.ExitCode : 124;
        }
    }
}
