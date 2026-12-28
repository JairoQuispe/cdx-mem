using System;
using System.Diagnostics;
using System.IO;
using System.Text;
using System.Threading.Tasks;
namespace CdxMem {
    public static class RawProcessRelay {
        private static string Quote(string value) {
            var result = new StringBuilder("\"");
            int slashes = 0;
            foreach (char c in value) {
                if (c == '\\') { slashes++; continue; }
                if (c == '"') {
                    result.Append('\\', slashes * 2 + 1).Append(c);
                    slashes = 0;
                    continue;
                }
                result.Append('\\', slashes).Append(c);
                slashes = 0;
            }
            return result.Append('\\', slashes * 2).Append('"').ToString();
        }
        private static async Task Pump(Stream input, Stream output, bool closeOutput) {
            try {
                var buffer = new byte[8192];
                int count;
                while ((count = await input.ReadAsync(buffer, 0, buffer.Length).ConfigureAwait(false)) > 0) {
                    await output.WriteAsync(buffer, 0, count).ConfigureAwait(false);
                    await output.FlushAsync().ConfigureAwait(false);
                }
            }
            catch (IOException) { }
            catch (ObjectDisposedException) { }
            finally { if (closeOutput) { try { output.Close(); } catch (IOException) { } } }
        }
        public static int Run(string executable, string[] arguments, string directory) {
            var quoted = new string[arguments.Length];
            for (int i = 0; i < arguments.Length; i++) quoted[i] = Quote(arguments[i]);
            var start = new ProcessStartInfo(executable, String.Join(" ", quoted));
            start.UseShellExecute = false;
            start.CreateNoWindow = true;
            start.WorkingDirectory = directory;
            start.RedirectStandardInput = Console.IsInputRedirected;
            start.RedirectStandardOutput = true;
            start.RedirectStandardError = true;
            using (var process = Process.Start(start)) {
                Task input = start.RedirectStandardInput
                    ? Task.Run(() => Pump(Console.OpenStandardInput(), process.StandardInput.BaseStream, true))
                    : null;
                var output = Task.Run(() => Pump(process.StandardOutput.BaseStream, Console.OpenStandardOutput(), false));
                var error = Task.Run(() => Pump(process.StandardError.BaseStream, Console.OpenStandardError(), false));
                process.WaitForExit();
                Task.WaitAll(output, error);
                if (input != null && input.IsCompleted) { try { input.Wait(); } catch (AggregateException) { } }
                return process.ExitCode;
            }
        }
    }
}
