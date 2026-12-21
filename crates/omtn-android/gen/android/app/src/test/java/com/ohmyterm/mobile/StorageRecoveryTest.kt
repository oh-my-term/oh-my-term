package com.ohmyterm.mobile

import java.security.GeneralSecurityException
import javax.crypto.AEADBadTagException
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class StorageRecoveryTest {
    @Test
    fun recoverableStorageFailureDetectsAeadTagChain() {
        val err = RuntimeException(
            "outer",
            GeneralSecurityException("tink failed", AEADBadTagException("bad tag")),
        )

        assertTrue(Storage.isRecoverableStorageFailure(err))
    }

    @Test
    fun recoverableStorageFailureRejectsUnrelatedExceptions() {
        assertFalse(Storage.isRecoverableStorageFailure(IllegalStateException("boom")))
    }
}
