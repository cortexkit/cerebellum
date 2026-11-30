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
                        for (int i = 0; i < 64; i++)
                        {
                            string header = reader.ReadLine();
                            if (String.IsNullOrEmpty(header)) break;
                            if (header.StartsWith("Cookie:", StringComparison.OrdinalIgnoreCase))
                            {
                                foreach (string value in header.Substring(7).Split(';'))
                                    if (value.Trim() == Cookie) signedIn = true;
                            }
                        }
                        string status = "200 OK";
                        string extra = "";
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
                        else status = "404 Not Found";
                        byte[] content = Encoding.UTF8.GetBytes(body);
                        byte[] response = Encoding.ASCII.GetBytes("HTTP/1.1 " + status +
                            "\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: " +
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
