package dev.gesang.app.platform

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import java.security.KeyPairGenerator
import java.security.KeyStore
import java.security.PrivateKey
import java.security.Signature
import java.security.spec.ECGenParameterSpec

/**
 * Hardware-backed Android Keystore ECDSA P-256 key manager for no-GMS biometric login
 * and high-risk step-up verification (`BiometricPrompt` + `CryptoObject`).
 */
object BiometricKeyManager {
    private const val ANDROID_KEYSTORE = "AndroidKeyStore"
    const val KEY_ALIAS = "gesang_bio_ec_p256"

    fun hasEnrolledKey(): Boolean {
        val ks = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        return ks.containsAlias(KEY_ALIAS)
    }

    /**
     * Generates a fresh `secp256r1` key pair inside Android Keystore requiring user biometric
     * authentication before signing, and returns its Base64-encoded DER SubjectPublicKeyInfo.
     */
    fun generateKeyPair(): String {
        val kpg = KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC, ANDROID_KEYSTORE)
        val spec =
            KeyGenParameterSpec.Builder(
                    KEY_ALIAS,
                    KeyProperties.PURPOSE_SIGN or KeyProperties.PURPOSE_VERIFY,
                )
                .setAlgorithmParameterSpec(ECGenParameterSpec("secp256r1"))
                .setDigests(KeyProperties.DIGEST_SHA256)
                .setUserAuthenticationRequired(true)
                .build()
        kpg.initialize(spec)
        val kp = kpg.generateKeyPair()
        return Base64.encodeToString(kp.public.encoded, Base64.NO_WRAP)
    }

    fun prepareSignature(): Signature {
        val ks = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        val privateKey = ks.getKey(KEY_ALIAS, null) as PrivateKey
        return Signature.getInstance("SHA256withECDSA").apply { initSign(privateKey) }
    }

    fun signMessage(signature: Signature, payload: ByteArray): String {
        signature.update(payload)
        return Base64.encodeToString(signature.sign(), Base64.NO_WRAP)
    }
}
