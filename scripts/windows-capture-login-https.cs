// Compiled by the hosted headful fixture; no server code is linked into cerebellum.
using System;
using System.IO;
using System.Net;
using System.Net.Security;
using System.Net.Sockets;
using System.Security.Cryptography.X509Certificates;
using System.Text;
using System.Threading.Tasks;

public static class CaptureLoginHttpsFixture
{
    private const string Cookie = "ck_fixture=synthetic-capture-login";

    private const string FillPage = @"<!doctype html>
<form id=decoy>
  <label>Outer username <input type=email autocomplete=username></label>
  <label>Outer password <input type=password autocomplete=current-password></label>
</form>
<button type=button id=inspect>Inspect fixture fields</button>
<p id=report>Fixture fields not checked</p>
<iframe id=owner title='Sign-in owner' src=/fill-owner></iframe>
<script>
  let outerChanges = 0;
  document.querySelector('#decoy').addEventListener('input', () => outerChanges++);
  document.querySelector('#inspect').addEventListener('click', () =>
    document.querySelector('#owner').contentWindow.reportFillState(outerChanges));
</script>";

    private const string FillOwnerPage = @"<!doctype html>
<form>
  <label>Owner username <input id=user type=email autocomplete=username></label>
  <label>Owner password <input id=pass type=password autocomplete=current-password></label>
  <label>Other password <input id=other type=password autocomplete=new-password></label>
</form>
<p id=echo></p>
<script>
  const user = document.querySelector('#user');
  const pass = document.querySelector('#pass');
  const other = document.querySelector('#other');
  const echo = document.querySelector('#echo');
  const report = parent.document.querySelector('#report');
  const changes = [];
  let checks = 0;
  document.addEventListener('input', event => changes.push(event.target.id));
  window.reportFillState = async outerChanges => {
    const check = ++checks;
    const outerEmpty = Array.from(parent.document.querySelectorAll('#decoy input')).every(input => !input.value);
    if (!user.value && !pass.value && !other.value && outerEmpty && !outerChanges && !changes.length) {
      report.textContent = 'Fixture fields empty ' + check;
      return;
    }
    report.textContent = 'Fixture unexpected input ' + check;
    if (!pass.value) return;
    // A page can copy a filled value into readable text. Snapshotting this
    // echo exercises the protection without putting the expected value in HTML.
    echo.textContent = 'Fixture echo: ' + pass.value;
    const bytes = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(pass.value));
    const hash = Array.from(new Uint8Array(bytes), b => b.toString(16).padStart(2, '0')).join('');
    if (hash === '7331200ee0ee55546b0fa0fb223f3fcc76801b369939d6caf6afce0b9d58a586' &&
        user.value === 'windows-fixture@example.test' && !other.value && outerEmpty &&
        !outerChanges && changes.join(',') === 'user,pass') {
      report.textContent = 'Fixture owner fields only ' + check;
    }
  };
</script>";

    // The sign-in fields stand outside any form, as on sites that send the
    // login by script.
    private const string FormlessPage = @"<!doctype html>
<label>Visitor name <input id=visitor type=text name=visitor></label>
<label for=username>Formless username</label><input type=text name=username id=username>
<label for=password>Formless password</label><input type=password name=password id=password>
<button type=button id=inspect>Inspect fixture fields</button>
<p id=report>Fixture fields not checked</p>
<script>
  const visitor = document.querySelector('#visitor');
  const user = document.querySelector('#username');
  const pass = document.querySelector('#password');
  const report = document.querySelector('#report');
  const changes = [];
  let checks = 0;
  document.addEventListener('input', event => changes.push(event.target.id));
  document.querySelector('#inspect').addEventListener('click', async () => {
    const check = ++checks;
    if (!visitor.value && !user.value && !pass.value && !changes.length) {
      report.textContent = 'Formless fields empty ' + check;
      return;
    }
    report.textContent = 'Fixture unexpected input ' + check;
    const bytes = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(pass.value));
    const hash = Array.from(new Uint8Array(bytes), b => b.toString(16).padStart(2, '0')).join('');
    if (hash === '7331200ee0ee55546b0fa0fb223f3fcc76801b369939d6caf6afce0b9d58a586' &&
        user.value === 'windows-fixture@example.test' && !visitor.value &&
        changes.join(',') === 'username,password') {
      report.textContent = 'Formless fields filled ' + check;
    }
  });
</script>";

    // A new document is not a cache hit. Chrome may restore the user name in it;
    // report that navigation separately and never clear a restored password.
    private static readonly string KeptPage = FormlessPage + @"
<script>
  if (performance.getEntriesByType('navigation')[0].type === 'back_forward') {
    let passwordRestored = false;
    const checkReload = () => {
      passwordRestored ||= pass.value.length !== 0;
      user.value = '';
    };
    checkReload();
    document.addEventListener('DOMContentLoaded', checkReload);
    addEventListener('pageshow', () => {
      checkReload();
      const why = performance.getEntriesByType('navigation')[0].notRestoredReasons;
      report.textContent = passwordRestored ? 'Fixture password restored' :
        'Fixture page loaded anew: ' + JSON.stringify(why && why.reasons);
    });
  }
</script>";

    // The answer goes into a frame, so the form stays on the page and a second press
    // would arrive as well.
    private const string SignInPage = @"<!doctype html>
<form method=post action=/session target=answer>
  <label>Sign-in username <input type=email name=username autocomplete=username></label>
  <label>Sign-in password <input type=password name=password autocomplete=current-password></label>
  <button>Sign in to the fixture</button>
</form>
<iframe name=answer title='Fixture answer'></iframe>";

    private static int formsReceived;

    // Chrome loads a page anew when it kept no copy of it, and then puts back the user
    // name, but not the password. An unload handler rules a copy out, but Chrome
    // ignores such a handler unless the page's Permissions-Policy header asks for it.
    // Each load says how the page was shown and how much each field held, and empties
    // the fields, so that no value leaves the page.
    private const string RestoredPage = @"<!doctype html>
<label for=username>Restored username</label><input type=text name=username id=username>
<label for=password>Restored password</label><input type=FIRST-TYPE name=password id=password>
<p id=report>Fixture load not reported</p>
<p id=shown>Fixture password hidden</p>
<script>
  const user = document.querySelector('#username');
  const pass = document.querySelector('#password');
  const held = { username: 0, password: 0 };
  const sample = () => {
    held.username = Math.max(held.username, user.value.length);
    held.password = Math.max(held.password, pass.value.length);
    user.value = '';
    pass.value = '';
  };
  sample();
  pass.type = 'password';
  document.addEventListener('DOMContentLoaded', sample);
  addEventListener('unload', () => {});
  addEventListener('pageshow', event => {
    sample();
    setTimeout(() => {
      sample();
      const load = performance.getEntriesByType('navigation')[0];
      const amount = length => length ? length + ' characters' : 'empty';
      document.querySelector('#report').textContent = 'Fixture load ' + load.type +
        (event.persisted ? ' from a kept copy' : ' anew') +
        ', username ' + amount(held.username) + ', password ' + amount(held.password) + '.';
      if (SHOWS-PASSWORD) pass.addEventListener('change', () => setTimeout(() => {
        pass.type = 'text';
        document.querySelector('#shown').textContent = 'Fixture password shown';
      }, 200));
    }, 500);
  });
</script>";

    // The page this many steps further on, given after the question mark. Chrome keeps
    // only a handful of the pages that a tab has left, so the first one is dropped.
    private const string OnwardPage = @"<!doctype html>
<p>Fixture page further on</p>
<button type=button onclick='history.go(-Number(location.search.slice(1)))'>Go back</button>";

    private const string AwayPage = @"<!doctype html>
<p>Fixture page in between</p>
<button type=button onclick='history.back()'>Go back</button>";

    public static void Run(X509Certificate2 certificate, string ready, string signIn)
    {
        var listener = new TcpListener(IPAddress.Loopback, 443);
        listener.Start();
        try
        {
            File.WriteAllText(ready, "loopback TLS listener ready");
            while (true)
            {
                TcpClient client = listener.AcceptTcpClient();
                _ = Task.Run(() => Serve(client, certificate, signIn));
            }
        }
        finally { listener.Stop(); }
    }

    private static void Serve(TcpClient client, X509Certificate2 certificate, string signIn)
    {
        using (client)
        {
            client.ReceiveTimeout = 5000;
            client.SendTimeout = 5000;
            try
            {
                using (var tls = new SslStream(client.GetStream(), false))
                {
                    tls.AuthenticateAsServer(certificate);
                    using (var reader = new StreamReader(tls, Encoding.ASCII, false, 1024, true))
                    {
                        string request = reader.ReadLine() ?? "";
                        bool signedIn = false;
                        int bodyLength = 0;
                        for (int i = 0; i < 64; i++)
                        {
                            string header = reader.ReadLine();
                            if (String.IsNullOrEmpty(header)) break;
                            if (header.StartsWith("Content-Length:", StringComparison.OrdinalIgnoreCase))
                                Int32.TryParse(header.Substring(15).Trim(), out bodyLength);
                            if (header.StartsWith("Cookie:", StringComparison.OrdinalIgnoreCase))
                            {
                                foreach (string value in header.Substring(7).Split(';'))
                                    if (value.Trim() == Cookie) signedIn = true;
                            }
                        }
                        string status = "200 OK";
                        string extra = "";
                        string cache = "no-store";
                        string body = "";
                        if (request.StartsWith("GET /login ", StringComparison.Ordinal))
                        {
                            body = "<!doctype html><form><input type=password name=fictional></form><script>" +
                                "setInterval(async()=>{if((await fetch('/sign-in-ready')).status===204)" +
                                "location.replace('/signed-in')},200);</script>";
                        }
                        else if (request.StartsWith("GET /sign-in-ready ", StringComparison.Ordinal))
                            status = File.Exists(signIn) ? "204 No Content" : "404 Not Found";
                        else if (request.StartsWith("GET /signed-in ", StringComparison.Ordinal) && File.Exists(signIn))
                        {
                            extra = "Set-Cookie: " + Cookie + "; Path=/; Secure; HttpOnly; SameSite=Lax\r\n";
                            body = "<!doctype html><p>Fixture signed in</p>";
                        }
                        else if (request.StartsWith("GET /fetch ", StringComparison.Ordinal))
                        {
                            status = signedIn ? "200 OK" : "401 Unauthorized";
                            body = signedIn ? "<!doctype html><p>Fixture session verified</p>" : "Sign in first";
                        }
                        else if (request.StartsWith("GET /fill ", StringComparison.Ordinal))
                            body = FillPage;
                        else if (request.StartsWith("GET /fill-owner ", StringComparison.Ordinal))
                            body = FillOwnerPage;
                        else if (request.StartsWith("GET /fill-formless ", StringComparison.Ordinal))
                            body = FormlessPage;
                        else if (request.StartsWith("GET /fill-sign-in ", StringComparison.Ordinal))
                            body = SignInPage;
                        else if (request.StartsWith("POST /session ", StringComparison.Ordinal))
                        {
                            // Closing with the form unread would reset the connection.
                            reader.ReadBlock(new char[Math.Min(bodyLength, 4096)], 0, Math.Min(bodyLength, 4096));
                            body = "<!doctype html><p>Fixture forms received: " +
                                System.Threading.Interlocked.Increment(ref formsReceived) + "</p>";
                        }
                        else if (request.StartsWith("GET /fill-kept ", StringComparison.Ordinal))
                        {
                            // Chrome may keep only a page that allows storing.
                            body = KeptPage;
                            cache = "no-cache";
                        }
                        else if (request.StartsWith("GET /fill-restored", StringComparison.Ordinal))
                        {
                            // Some pages show the password on request, and some send the
                            // field as plain text and hide it only by script.
                            bool plain = request.StartsWith("GET /fill-restored-plain-text ", StringComparison.Ordinal);
                            bool shown = plain || request.StartsWith("GET /fill-restored-shown ", StringComparison.Ordinal);
                            body = RestoredPage.Replace("FIRST-TYPE", plain ? "text" : "password")
                                .Replace("SHOWS-PASSWORD", shown ? "true" : "false");
                            if (!request.StartsWith("GET /fill-restored-unstored ", StringComparison.Ordinal))
                                cache = "no-cache";
                            extra = "Permissions-Policy: unload=(self)\r\n";
                        }
                        else if (request.StartsWith("GET /onward?", StringComparison.Ordinal))
                            body = OnwardPage;
                        else if (request.StartsWith("GET /away ", StringComparison.Ordinal))
                            body = AwayPage;
                        else status = "404 Not Found";
                        byte[] content = Encoding.UTF8.GetBytes(body);
                        byte[] response = Encoding.ASCII.GetBytes("HTTP/1.1 " + status +
                            "\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: " + cache + "\r\nConnection: close\r\nContent-Length: " +
                            content.Length + "\r\n" + extra + "\r\n");
                        tls.Write(response, 0, response.Length);
                        tls.Write(content, 0, content.Length);
                        tls.Flush();
                    }
                }
            }
            catch (IOException) { /* Chrome sometimes closes speculative connections without a request. */ }
            catch (System.Security.Authentication.AuthenticationException) { /* No request on failed TLS. */ }
        }
    }
}
