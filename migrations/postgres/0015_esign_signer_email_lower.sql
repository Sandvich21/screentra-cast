-- Portal sign-in and signing-link checks look signers up with LOWER(email) = $1, which the plain
-- idx_esign_signers_email index cannot serve. Index the lowercased address instead.
CREATE INDEX IF NOT EXISTS idx_esign_signers_email_lower ON esign_signers (LOWER(email));
