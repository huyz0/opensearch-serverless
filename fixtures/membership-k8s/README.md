# Membership Kubernetes fixtures

`ca.pem`: a throwaway self-signed certificate (`openssl req -x509 -newkey rsa:2048 -nodes -subj /CN=test-ca`, key discarded), used only to test that a CA file's certificates become the trust roots.
