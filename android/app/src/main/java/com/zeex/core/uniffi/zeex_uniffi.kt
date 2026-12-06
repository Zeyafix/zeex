@file:Suppress("NAME_SHADOWING")

package com.zeex.core.uniffi

import com.sun.jna.Library
import com.sun.jna.IntegerType
import com.sun.jna.Native
import com.sun.jna.Pointer
import com.sun.jna.Structure
import com.sun.jna.Callback
import com.sun.jna.ptr.*
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.nio.CharBuffer
import java.nio.charset.CodingErrorAction
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.ConcurrentHashMap
import com.zeex.core.uniffi.contracts.ContractVersion
import com.zeex.core.uniffi.contracts.CoreCommand
import com.zeex.core.uniffi.contracts.CoreEvent
import com.zeex.core.uniffi.contracts.FfiConverterTypeContractVersion
import com.zeex.core.uniffi.contracts.FfiConverterTypeCoreCommand
import com.zeex.core.uniffi.contracts.FfiConverterTypeCoreEvent
import com.zeex.core.uniffi.contracts.FfiConverterTypePcAccessTransportSettings
import com.zeex.core.uniffi.contracts.FfiConverterTypeZeexError
import com.zeex.core.uniffi.contracts.PcAccessTransportSettings
import com.zeex.core.uniffi.contracts.ZeexException
import java.util.concurrent.atomic.AtomicBoolean
import com.zeex.core.uniffi.contracts.RustBuffer as RustBufferContractVersion
import com.zeex.core.uniffi.contracts.RustBuffer as RustBufferCoreCommand
import com.zeex.core.uniffi.contracts.RustBuffer as RustBufferCoreEvent
import com.zeex.core.uniffi.contracts.RustBuffer as RustBufferPcAccessTransportSettings
import com.zeex.core.uniffi.contracts.RustBuffer as RustBufferZeexError

@Structure.FieldOrder("capacity", "len", "data")
open class RustBuffer : Structure() {

    @JvmField var capacity: Long = 0
    @JvmField var len: Long = 0
    @JvmField var data: Pointer? = null

    class ByValue: RustBuffer(), Structure.ByValue
    class ByReference: RustBuffer(), Structure.ByReference

   internal fun setValue(other: RustBuffer) {
        capacity = other.capacity
        len = other.len
        data = other.data
    }

    companion object {
        internal fun alloc(size: ULong = 0UL) = uniffiRustCall() { status ->

            UniffiLib.ffi_zeex_uniffi_rustbuffer_alloc(size.toLong(), status)
        }.also {
            if(it.data == null) {
               throw RuntimeException("RustBuffer.alloc() returned null data pointer (size=${size})")
           }
        }

        internal fun create(capacity: ULong, len: ULong, data: Pointer?): RustBuffer.ByValue {
            var buf = RustBuffer.ByValue()
            buf.capacity = capacity.toLong()
            buf.len = len.toLong()
            buf.data = data
            return buf
        }

        internal fun free(buf: RustBuffer.ByValue) = uniffiRustCall() { status ->
            UniffiLib.ffi_zeex_uniffi_rustbuffer_free(buf, status)
        }
    }

    @Suppress("TooGenericExceptionThrown")
    fun asByteBuffer() =
        this.data?.getByteBuffer(0, this.len)?.also {
            it.order(ByteOrder.BIG_ENDIAN)
        }
}

@Structure.FieldOrder("len", "data")
internal open class ForeignBytes : Structure() {
    @JvmField var len: Int = 0
    @JvmField var data: Pointer? = null

    class ByValue : ForeignBytes(), Structure.ByValue
}

internal object FfiConverterByRefBytes : FfiConverter<java.nio.ByteBuffer, ForeignBytes.ByValue> {
    override fun lower(value: java.nio.ByteBuffer): ForeignBytes.ByValue {
        require(value.isDirect) { "UniFFI zero-copy &[u8] requires a direct ByteBuffer. Use ByteBuffer.allocateDirect()." }
        val remaining = value.remaining()
        val fb = ForeignBytes.ByValue()
        fb.len = remaining

        fb.data = if (remaining == 0) null else com.sun.jna.Native.getDirectBufferPointer(value)?.share(value.position().toLong())
        return fb
    }

    override fun lift(value: ForeignBytes.ByValue): java.nio.ByteBuffer =
        error("ByRef bytes cannot be lifted: zero-copy &[u8] only flows foreign->Rust")

    override fun read(buf: java.nio.ByteBuffer): java.nio.ByteBuffer =
        error("ByRef bytes cannot be read from a buffer: zero-copy &[u8] is only supported in argument position, not nested in records/options/etc.")

    override fun write(value: java.nio.ByteBuffer, buf: java.nio.ByteBuffer): Unit =
        error("ByRef bytes cannot be written to a buffer: zero-copy &[u8] is only supported in argument position, not nested in records/options/etc.")

    override fun allocationSize(value: java.nio.ByteBuffer): ULong =
        error("ByRef bytes have no RustBuffer allocation size: zero-copy &[u8] is only supported in argument position, not nested in records/options/etc.")
}

public interface FfiConverter<KotlinType, FfiType> {

    fun lift(value: FfiType): KotlinType

    fun lower(value: KotlinType): FfiType

    fun read(buf: ByteBuffer): KotlinType

    fun allocationSize(value: KotlinType): ULong

    fun write(value: KotlinType, buf: ByteBuffer)

    fun lowerIntoRustBuffer(value: KotlinType): RustBuffer.ByValue {
        val rbuf = RustBuffer.alloc(allocationSize(value))
        try {
            val bbuf = checkNotNull(rbuf.data).getByteBuffer(0, rbuf.capacity).also {
                it.order(ByteOrder.BIG_ENDIAN)
            }
            write(value, bbuf)
            rbuf.writeField("len", bbuf.position().toLong())
            return rbuf
        } catch (e: Throwable) {
            RustBuffer.free(rbuf)
            throw e
        }
    }

    fun liftFromRustBuffer(rbuf: RustBuffer.ByValue): KotlinType {
        val byteBuf = checkNotNull(rbuf.asByteBuffer())
        try {
           val item = read(byteBuf)
           if (byteBuf.hasRemaining()) {
               throw RuntimeException("junk remaining in buffer after lifting, something is very wrong!!")
           }
           return item
        } finally {
            RustBuffer.free(rbuf)
        }
    }
}

public interface FfiConverterRustBuffer<KotlinType>: FfiConverter<KotlinType, RustBuffer.ByValue> {
    override fun lift(value: RustBuffer.ByValue) = liftFromRustBuffer(value)
    override fun lower(value: KotlinType) = lowerIntoRustBuffer(value)
}

internal const val UNIFFI_CALL_SUCCESS = 0.toByte()
internal const val UNIFFI_CALL_ERROR = 1.toByte()
internal const val UNIFFI_CALL_UNEXPECTED_ERROR = 2.toByte()

@Structure.FieldOrder("code", "error_buf")
internal open class UniffiRustCallStatus : Structure() {
    @JvmField var code: Byte = 0
    @JvmField var error_buf: RustBuffer.ByValue = RustBuffer.ByValue()

    class ByValue: UniffiRustCallStatus(), Structure.ByValue

    fun isSuccess(): Boolean {
        return code == UNIFFI_CALL_SUCCESS
    }

    fun isError(): Boolean {
        return code == UNIFFI_CALL_ERROR
    }

    fun isPanic(): Boolean {
        return code == UNIFFI_CALL_UNEXPECTED_ERROR
    }

    companion object {
        fun create(code: Byte, errorBuf: RustBuffer.ByValue): UniffiRustCallStatus.ByValue {
            val callStatus = UniffiRustCallStatus.ByValue()
            callStatus.code = code
            callStatus.error_buf = errorBuf
            return callStatus
        }
    }
}

class InternalException(message: String) : kotlin.Exception(message)

interface UniffiRustCallStatusErrorHandler<E> {
    fun lift(error_buf: RustBuffer.ByValue): E;
}

internal object UniffiRustCallStatusBuffer {
    private val size: Int = UniffiRustCallStatus().size()

    private val buffer = object : ThreadLocal<com.sun.jna.Memory>() {
        override fun initialValue() = com.sun.jna.Memory(size.toLong()).also { it.clear() }
    }

    fun get(): Pointer = checkNotNull(buffer.get())

    fun takeFailure(buffer: Pointer): UniffiRustCallStatus {
        val status = UniffiRustCallStatus()
        status.pointer.write(0, buffer.getByteArray(0, size), 0, size)
        status.read()
        buffer.setByte(0, UNIFFI_CALL_SUCCESS)
        return status
    }
}

private inline fun <U, E: kotlin.Exception> uniffiRustCallWithError(errorHandler: UniffiRustCallStatusErrorHandler<E>, callback: (Pointer) -> U): U {
    val status = UniffiRustCallStatusBuffer.get()
    val return_value = callback(status)

    if (status.getByte(0) != UNIFFI_CALL_SUCCESS) {
        uniffiHandleCallError(errorHandler, UniffiRustCallStatusBuffer.takeFailure(status))
    }
    return return_value
}

private fun<E: kotlin.Exception> uniffiHandleCallError(errorHandler: UniffiRustCallStatusErrorHandler<E>, status: UniffiRustCallStatus): Nothing {
    if (status.isError()) {
        throw errorHandler.lift(status.error_buf)
    } else if (status.isPanic()) {

        if (status.error_buf.len > 0) {
            throw InternalException(FfiConverterString.lift(status.error_buf))
        } else {
            throw InternalException("Rust panic")
        }
    } else {
        throw InternalException("Unknown rust call status: ${status.code}")
    }
}

object UniffiNullRustCallStatusErrorHandler: UniffiRustCallStatusErrorHandler<InternalException> {
    override fun lift(error_buf: RustBuffer.ByValue): InternalException {
        RustBuffer.free(error_buf)
        return InternalException("Unexpected CALL_ERROR")
    }
}

private inline fun <U> uniffiRustCall(callback: (Pointer) -> U): U {
    return uniffiRustCallWithError(UniffiNullRustCallStatusErrorHandler, callback)
}

internal inline fun<T> uniffiTraitInterfaceCall(
    callStatus: UniffiRustCallStatus,
    makeCall: () -> T,
    writeReturn: (T) -> Unit,
) {
    try {
        writeReturn(makeCall())
    } catch(e: kotlin.Throwable) {
        val err = try { e.stackTraceToString() } catch(_: Throwable) { "" }
        callStatus.code = UNIFFI_CALL_UNEXPECTED_ERROR
        callStatus.error_buf = FfiConverterString.lower(err)
    }
}

internal inline fun<T, reified E: Throwable> uniffiTraitInterfaceCallWithError(
    callStatus: UniffiRustCallStatus,
    makeCall: () -> T,
    writeReturn: (T) -> Unit,
    lowerError: (E) -> RustBuffer.ByValue
) {
    try {
        writeReturn(makeCall())
    } catch(e: kotlin.Throwable) {
        if (e is E) {
            callStatus.code = UNIFFI_CALL_ERROR
            callStatus.error_buf = lowerError(e)
        } else {
            val err = try { e.stackTraceToString() } catch(_: Throwable) { "" }
            callStatus.code = UNIFFI_CALL_UNEXPECTED_ERROR
            callStatus.error_buf = FfiConverterString.lower(err)
        }
    }
}

private const val UNIFFI_HANDLEMAP_INITIAL = 1.toLong()
private const val UNIFFI_HANDLEMAP_DELTA = 2.toLong()

internal class UniffiHandleMap<T: Any> {
    private val map = ConcurrentHashMap<Long, T>()

    private val counter = java.util.concurrent.atomic.AtomicLong(UNIFFI_HANDLEMAP_INITIAL)

    val size: Int
        get() = map.size

    fun insert(obj: T): Long {
        val handle = counter.getAndAdd(UNIFFI_HANDLEMAP_DELTA)
        map.put(handle, obj)
        return handle
    }

    fun clone(handle: Long): Long {
        val obj = map.get(handle) ?: throw InternalException("UniffiHandleMap.clone: Invalid handle")
        return insert(obj)
    }

    fun get(handle: Long): T {
        return map.get(handle) ?: throw InternalException("UniffiHandleMap.get: Invalid handle")
    }

    fun remove(handle: Long): T {
        return map.remove(handle) ?: throw InternalException("UniffiHandleMap: Invalid handle")
    }
}

@Synchronized
private fun findLibraryName(componentName: String): String {
    val libOverride = System.getProperty("uniffi.component.$componentName.libraryOverride")
    if (libOverride != null) {
        return libOverride
    }
    return "zeex_uniffi"
}

internal interface UniffiRustFutureContinuationCallback : com.sun.jna.Callback {
    fun callback(`data`: Long,`pollResult`: Byte,)
}
internal interface UniffiForeignFutureDroppedCallback : com.sun.jna.Callback {
    fun callback(`handle`: Long,)
}
internal interface UniffiCallbackInterfaceFree : com.sun.jna.Callback {
    fun callback(`handle`: Long,)
}
internal interface UniffiCallbackInterfaceClone : com.sun.jna.Callback {
    fun callback(`handle`: Long,)
    : Long
}
@Structure.FieldOrder("handle", "free")
internal open class UniffiForeignFutureDroppedCallbackStruct(
    @JvmField internal var `handle`: Long = 0.toLong(),
    @JvmField internal var `free`: UniffiForeignFutureDroppedCallback? = null,
) : Structure() {
    class UniffiByValue(
        `handle`: Long = 0.toLong(),
        `free`: UniffiForeignFutureDroppedCallback? = null,
    ): UniffiForeignFutureDroppedCallbackStruct(`handle`,`free`,), Structure.ByValue

   internal fun uniffiSetValue(other: UniffiForeignFutureDroppedCallbackStruct) {
        `handle` = other.`handle`
        `free` = other.`free`
    }

}
@Structure.FieldOrder("returnValue", "callStatus")
internal open class UniffiForeignFutureResultU8(
    @JvmField internal var `returnValue`: Byte = 0.toByte(),
    @JvmField internal var `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
) : Structure() {
    class UniffiByValue(
        `returnValue`: Byte = 0.toByte(),
        `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
    ): UniffiForeignFutureResultU8(`returnValue`,`callStatus`,), Structure.ByValue

   internal fun uniffiSetValue(other: UniffiForeignFutureResultU8) {
        `returnValue` = other.`returnValue`
        `callStatus` = other.`callStatus`
    }

}
internal interface UniffiForeignFutureCompleteU8 : com.sun.jna.Callback {
    fun callback(`callbackData`: Long,`result`: UniffiForeignFutureResultU8.UniffiByValue,)
}
@Structure.FieldOrder("returnValue", "callStatus")
internal open class UniffiForeignFutureResultI8(
    @JvmField internal var `returnValue`: Byte = 0.toByte(),
    @JvmField internal var `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
) : Structure() {
    class UniffiByValue(
        `returnValue`: Byte = 0.toByte(),
        `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
    ): UniffiForeignFutureResultI8(`returnValue`,`callStatus`,), Structure.ByValue

   internal fun uniffiSetValue(other: UniffiForeignFutureResultI8) {
        `returnValue` = other.`returnValue`
        `callStatus` = other.`callStatus`
    }

}
internal interface UniffiForeignFutureCompleteI8 : com.sun.jna.Callback {
    fun callback(`callbackData`: Long,`result`: UniffiForeignFutureResultI8.UniffiByValue,)
}
@Structure.FieldOrder("returnValue", "callStatus")
internal open class UniffiForeignFutureResultU16(
    @JvmField internal var `returnValue`: Short = 0.toShort(),
    @JvmField internal var `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
) : Structure() {
    class UniffiByValue(
        `returnValue`: Short = 0.toShort(),
        `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
    ): UniffiForeignFutureResultU16(`returnValue`,`callStatus`,), Structure.ByValue

   internal fun uniffiSetValue(other: UniffiForeignFutureResultU16) {
        `returnValue` = other.`returnValue`
        `callStatus` = other.`callStatus`
    }

}
internal interface UniffiForeignFutureCompleteU16 : com.sun.jna.Callback {
    fun callback(`callbackData`: Long,`result`: UniffiForeignFutureResultU16.UniffiByValue,)
}
@Structure.FieldOrder("returnValue", "callStatus")
internal open class UniffiForeignFutureResultI16(
    @JvmField internal var `returnValue`: Short = 0.toShort(),
    @JvmField internal var `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
) : Structure() {
    class UniffiByValue(
        `returnValue`: Short = 0.toShort(),
        `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
    ): UniffiForeignFutureResultI16(`returnValue`,`callStatus`,), Structure.ByValue

   internal fun uniffiSetValue(other: UniffiForeignFutureResultI16) {
        `returnValue` = other.`returnValue`
        `callStatus` = other.`callStatus`
    }

}
internal interface UniffiForeignFutureCompleteI16 : com.sun.jna.Callback {
    fun callback(`callbackData`: Long,`result`: UniffiForeignFutureResultI16.UniffiByValue,)
}
@Structure.FieldOrder("returnValue", "callStatus")
internal open class UniffiForeignFutureResultU32(
    @JvmField internal var `returnValue`: Int = 0,
    @JvmField internal var `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
) : Structure() {
    class UniffiByValue(
        `returnValue`: Int = 0,
        `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
    ): UniffiForeignFutureResultU32(`returnValue`,`callStatus`,), Structure.ByValue

   internal fun uniffiSetValue(other: UniffiForeignFutureResultU32) {
        `returnValue` = other.`returnValue`
        `callStatus` = other.`callStatus`
    }

}
internal interface UniffiForeignFutureCompleteU32 : com.sun.jna.Callback {
    fun callback(`callbackData`: Long,`result`: UniffiForeignFutureResultU32.UniffiByValue,)
}
@Structure.FieldOrder("returnValue", "callStatus")
internal open class UniffiForeignFutureResultI32(
    @JvmField internal var `returnValue`: Int = 0,
    @JvmField internal var `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
) : Structure() {
    class UniffiByValue(
        `returnValue`: Int = 0,
        `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
    ): UniffiForeignFutureResultI32(`returnValue`,`callStatus`,), Structure.ByValue

   internal fun uniffiSetValue(other: UniffiForeignFutureResultI32) {
        `returnValue` = other.`returnValue`
        `callStatus` = other.`callStatus`
    }

}
internal interface UniffiForeignFutureCompleteI32 : com.sun.jna.Callback {
    fun callback(`callbackData`: Long,`result`: UniffiForeignFutureResultI32.UniffiByValue,)
}
@Structure.FieldOrder("returnValue", "callStatus")
internal open class UniffiForeignFutureResultU64(
    @JvmField internal var `returnValue`: Long = 0.toLong(),
    @JvmField internal var `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
) : Structure() {
    class UniffiByValue(
        `returnValue`: Long = 0.toLong(),
        `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
    ): UniffiForeignFutureResultU64(`returnValue`,`callStatus`,), Structure.ByValue

   internal fun uniffiSetValue(other: UniffiForeignFutureResultU64) {
        `returnValue` = other.`returnValue`
        `callStatus` = other.`callStatus`
    }

}
internal interface UniffiForeignFutureCompleteU64 : com.sun.jna.Callback {
    fun callback(`callbackData`: Long,`result`: UniffiForeignFutureResultU64.UniffiByValue,)
}
@Structure.FieldOrder("returnValue", "callStatus")
internal open class UniffiForeignFutureResultI64(
    @JvmField internal var `returnValue`: Long = 0.toLong(),
    @JvmField internal var `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
) : Structure() {
    class UniffiByValue(
        `returnValue`: Long = 0.toLong(),
        `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
    ): UniffiForeignFutureResultI64(`returnValue`,`callStatus`,), Structure.ByValue

   internal fun uniffiSetValue(other: UniffiForeignFutureResultI64) {
        `returnValue` = other.`returnValue`
        `callStatus` = other.`callStatus`
    }

}
internal interface UniffiForeignFutureCompleteI64 : com.sun.jna.Callback {
    fun callback(`callbackData`: Long,`result`: UniffiForeignFutureResultI64.UniffiByValue,)
}
@Structure.FieldOrder("returnValue", "callStatus")
internal open class UniffiForeignFutureResultF32(
    @JvmField internal var `returnValue`: Float = 0.0f,
    @JvmField internal var `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
) : Structure() {
    class UniffiByValue(
        `returnValue`: Float = 0.0f,
        `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
    ): UniffiForeignFutureResultF32(`returnValue`,`callStatus`,), Structure.ByValue

   internal fun uniffiSetValue(other: UniffiForeignFutureResultF32) {
        `returnValue` = other.`returnValue`
        `callStatus` = other.`callStatus`
    }

}
internal interface UniffiForeignFutureCompleteF32 : com.sun.jna.Callback {
    fun callback(`callbackData`: Long,`result`: UniffiForeignFutureResultF32.UniffiByValue,)
}
@Structure.FieldOrder("returnValue", "callStatus")
internal open class UniffiForeignFutureResultF64(
    @JvmField internal var `returnValue`: Double = 0.0,
    @JvmField internal var `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
) : Structure() {
    class UniffiByValue(
        `returnValue`: Double = 0.0,
        `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
    ): UniffiForeignFutureResultF64(`returnValue`,`callStatus`,), Structure.ByValue

   internal fun uniffiSetValue(other: UniffiForeignFutureResultF64) {
        `returnValue` = other.`returnValue`
        `callStatus` = other.`callStatus`
    }

}
internal interface UniffiForeignFutureCompleteF64 : com.sun.jna.Callback {
    fun callback(`callbackData`: Long,`result`: UniffiForeignFutureResultF64.UniffiByValue,)
}
@Structure.FieldOrder("returnValue", "callStatus")
internal open class UniffiForeignFutureResultRustBuffer(
    @JvmField internal var `returnValue`: RustBuffer.ByValue = RustBuffer.ByValue(),
    @JvmField internal var `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
) : Structure() {
    class UniffiByValue(
        `returnValue`: RustBuffer.ByValue = RustBuffer.ByValue(),
        `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
    ): UniffiForeignFutureResultRustBuffer(`returnValue`,`callStatus`,), Structure.ByValue

   internal fun uniffiSetValue(other: UniffiForeignFutureResultRustBuffer) {
        `returnValue` = other.`returnValue`
        `callStatus` = other.`callStatus`
    }

}
internal interface UniffiForeignFutureCompleteRustBuffer : com.sun.jna.Callback {
    fun callback(`callbackData`: Long,`result`: UniffiForeignFutureResultRustBuffer.UniffiByValue,)
}
@Structure.FieldOrder("callStatus")
internal open class UniffiForeignFutureResultVoid(
    @JvmField internal var `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
) : Structure() {
    class UniffiByValue(
        `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
    ): UniffiForeignFutureResultVoid(`callStatus`,), Structure.ByValue

   internal fun uniffiSetValue(other: UniffiForeignFutureResultVoid) {
        `callStatus` = other.`callStatus`
    }

}
internal interface UniffiForeignFutureCompleteVoid : com.sun.jna.Callback {
    fun callback(`callbackData`: Long,`result`: UniffiForeignFutureResultVoid.UniffiByValue,)
}

internal object IntegrityCheckingUniffiLib {
    init {
        Native.register(IntegrityCheckingUniffiLib::class.java, findLibraryName(componentName = "zeex_uniffi"))
        uniffiCheckContractApiVersion(this)
        uniffiCheckApiChecksums(this)
    }

    internal fun ensureInitialized() = Unit
    external fun uniffi_zeex_uniffi_checksum_func_contract_version(
    ): Int
    external fun uniffi_zeex_uniffi_checksum_func_default_pc_access_transport_settings(
    ): Int
    external fun uniffi_zeex_uniffi_checksum_func_dispatch_core_command(
    ): Int
    external fun uniffi_zeex_uniffi_checksum_func_validate_pc_access_transport_settings(
    ): Int
    external fun uniffi_zeex_uniffi_checksum_method_zeexpcaccessserver_ca_cert_der(
    ): Int
    external fun uniffi_zeex_uniffi_checksum_method_zeexpcaccessserver_ca_sha256_fingerprint(
    ): Int
    external fun uniffi_zeex_uniffi_checksum_method_zeexpcaccessserver_disable(
    ): Int
    external fun uniffi_zeex_uniffi_checksum_method_zeexpcaccessserver_enable(
    ): Int
    external fun uniffi_zeex_uniffi_checksum_method_zeexpcaccessserver_enable_ephemeral(
    ): Int
    external fun uniffi_zeex_uniffi_checksum_method_zeexpcaccessserver_execute_command(
    ): Int
    external fun uniffi_zeex_uniffi_checksum_method_zeexpcaccessserver_leaf_sha256_fingerprint(
    ): Int
    external fun uniffi_zeex_uniffi_checksum_method_zeexpcaccessserver_local_addr(
    ): Int
    external fun uniffi_zeex_uniffi_checksum_method_zeexpcaccessserver_on_network_changed(
    ): Int
    external fun uniffi_zeex_uniffi_checksum_method_zeexcoreruntime_execute(
    ): Int
    external fun uniffi_zeex_uniffi_checksum_constructor_zeexpcaccessserver_open(
    ): Int
    external fun uniffi_zeex_uniffi_checksum_constructor_zeexcoreruntime_open(
    ): Int
    external fun ffi_zeex_uniffi_uniffi_contract_version(
    ): Int

}

internal object UniffiLib {

    internal val CLEANER: UniffiCleaner by lazy {
        UniffiCleaner.create()
    }

    init {
        Native.register(UniffiLib::class.java, findLibraryName(componentName = "zeex_uniffi"))
        uniffiEnsureInitialized()
        com.zeex.core.uniffi.contracts.uniffiEnsureInitialized()

    }

    internal fun ensureInitialized() = Unit
    external fun uniffi_zeex_uniffi_fn_clone_zeexpcaccessserver(`handle`: Long,uniffi_out_err: Pointer,
    ): Long
    external fun uniffi_zeex_uniffi_fn_free_zeexpcaccessserver(`handle`: Long,uniffi_out_err: Pointer,
    ): Unit
    external fun uniffi_zeex_uniffi_fn_constructor_zeexpcaccessserver_open(`stateDir`: RustBuffer.ByValue,`storageRoot`: RustBuffer.ByValue,uniffi_out_err: Pointer,
    ): Long
    external fun uniffi_zeex_uniffi_fn_method_zeexpcaccessserver_ca_cert_der(`ptr`: Long,uniffi_out_err: Pointer,
    ): RustBuffer.ByValue
    external fun uniffi_zeex_uniffi_fn_method_zeexpcaccessserver_ca_sha256_fingerprint(`ptr`: Long,uniffi_out_err: Pointer,
    ): RustBuffer.ByValue
    external fun uniffi_zeex_uniffi_fn_method_zeexpcaccessserver_disable(`ptr`: Long,uniffi_out_err: Pointer,
    ): RustBufferPcAccessTransportSettings.ByValue
    external fun uniffi_zeex_uniffi_fn_method_zeexpcaccessserver_enable(`ptr`: Long,`networkKey`: RustBuffer.ByValue,`localIps`: RustBuffer.ByValue,uniffi_out_err: Pointer,
    ): RustBufferPcAccessTransportSettings.ByValue
    external fun uniffi_zeex_uniffi_fn_method_zeexpcaccessserver_enable_ephemeral(`ptr`: Long,`networkKey`: RustBuffer.ByValue,`localIps`: RustBuffer.ByValue,uniffi_out_err: Pointer,
    ): RustBufferPcAccessTransportSettings.ByValue
    external fun uniffi_zeex_uniffi_fn_method_zeexpcaccessserver_execute_command(`ptr`: Long,`command`: RustBufferCoreCommand.ByValue,uniffi_out_err: Pointer,
    ): RustBufferCoreEvent.ByValue
    external fun uniffi_zeex_uniffi_fn_method_zeexpcaccessserver_leaf_sha256_fingerprint(`ptr`: Long,uniffi_out_err: Pointer,
    ): RustBuffer.ByValue
    external fun uniffi_zeex_uniffi_fn_method_zeexpcaccessserver_local_addr(`ptr`: Long,uniffi_out_err: Pointer,
    ): RustBuffer.ByValue
    external fun uniffi_zeex_uniffi_fn_method_zeexpcaccessserver_on_network_changed(`ptr`: Long,`networkKey`: RustBuffer.ByValue,`localIps`: RustBuffer.ByValue,uniffi_out_err: Pointer,
    ): RustBufferPcAccessTransportSettings.ByValue
    external fun uniffi_zeex_uniffi_fn_clone_zeexcoreruntime(`handle`: Long,uniffi_out_err: Pointer,
    ): Long
    external fun uniffi_zeex_uniffi_fn_free_zeexcoreruntime(`handle`: Long,uniffi_out_err: Pointer,
    ): Unit
    external fun uniffi_zeex_uniffi_fn_constructor_zeexcoreruntime_open(`storageRoot`: RustBuffer.ByValue,uniffi_out_err: Pointer,
    ): Long
    external fun uniffi_zeex_uniffi_fn_method_zeexcoreruntime_execute(`ptr`: Long,`command`: RustBufferCoreCommand.ByValue,uniffi_out_err: Pointer,
    ): RustBufferCoreEvent.ByValue
    external fun uniffi_zeex_uniffi_fn_func_contract_version(uniffi_out_err: Pointer,
    ): RustBufferContractVersion.ByValue
    external fun uniffi_zeex_uniffi_fn_func_default_pc_access_transport_settings(uniffi_out_err: Pointer,
    ): RustBufferPcAccessTransportSettings.ByValue
    external fun uniffi_zeex_uniffi_fn_func_dispatch_core_command(`command`: RustBufferCoreCommand.ByValue,uniffi_out_err: Pointer,
    ): RustBufferCoreEvent.ByValue
    external fun uniffi_zeex_uniffi_fn_func_validate_pc_access_transport_settings(`settings`: RustBufferPcAccessTransportSettings.ByValue,uniffi_out_err: Pointer,
    ): Unit
    external fun ffi_zeex_uniffi_rustbuffer_alloc(`size`: Long,uniffi_out_err: Pointer,
    ): RustBuffer.ByValue
    external fun ffi_zeex_uniffi_rustbuffer_from_bytes(`bytes`: ForeignBytes.ByValue,uniffi_out_err: Pointer,
    ): RustBuffer.ByValue
    external fun ffi_zeex_uniffi_rustbuffer_free(`buf`: RustBuffer.ByValue,uniffi_out_err: Pointer,
    ): Unit
    external fun ffi_zeex_uniffi_rustbuffer_reserve(`buf`: RustBuffer.ByValue,`additional`: Long,uniffi_out_err: Pointer,
    ): RustBuffer.ByValue
    external fun ffi_zeex_uniffi_rust_future_poll_u8(`handle`: Long,`callback`: UniffiRustFutureContinuationCallback,`callbackData`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_cancel_u8(`handle`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_free_u8(`handle`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_complete_u8(`handle`: Long,uniffi_out_err: Pointer,
    ): Int
    external fun ffi_zeex_uniffi_rust_future_poll_i8(`handle`: Long,`callback`: UniffiRustFutureContinuationCallback,`callbackData`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_cancel_i8(`handle`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_free_i8(`handle`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_complete_i8(`handle`: Long,uniffi_out_err: Pointer,
    ): Byte
    external fun ffi_zeex_uniffi_rust_future_poll_u16(`handle`: Long,`callback`: UniffiRustFutureContinuationCallback,`callbackData`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_cancel_u16(`handle`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_free_u16(`handle`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_complete_u16(`handle`: Long,uniffi_out_err: Pointer,
    ): Int
    external fun ffi_zeex_uniffi_rust_future_poll_i16(`handle`: Long,`callback`: UniffiRustFutureContinuationCallback,`callbackData`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_cancel_i16(`handle`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_free_i16(`handle`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_complete_i16(`handle`: Long,uniffi_out_err: Pointer,
    ): Short
    external fun ffi_zeex_uniffi_rust_future_poll_u32(`handle`: Long,`callback`: UniffiRustFutureContinuationCallback,`callbackData`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_cancel_u32(`handle`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_free_u32(`handle`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_complete_u32(`handle`: Long,uniffi_out_err: Pointer,
    ): Int
    external fun ffi_zeex_uniffi_rust_future_poll_i32(`handle`: Long,`callback`: UniffiRustFutureContinuationCallback,`callbackData`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_cancel_i32(`handle`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_free_i32(`handle`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_complete_i32(`handle`: Long,uniffi_out_err: Pointer,
    ): Int
    external fun ffi_zeex_uniffi_rust_future_poll_u64(`handle`: Long,`callback`: UniffiRustFutureContinuationCallback,`callbackData`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_cancel_u64(`handle`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_free_u64(`handle`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_complete_u64(`handle`: Long,uniffi_out_err: Pointer,
    ): Long
    external fun ffi_zeex_uniffi_rust_future_poll_i64(`handle`: Long,`callback`: UniffiRustFutureContinuationCallback,`callbackData`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_cancel_i64(`handle`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_free_i64(`handle`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_complete_i64(`handle`: Long,uniffi_out_err: Pointer,
    ): Long
    external fun ffi_zeex_uniffi_rust_future_poll_f32(`handle`: Long,`callback`: UniffiRustFutureContinuationCallback,`callbackData`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_cancel_f32(`handle`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_free_f32(`handle`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_complete_f32(`handle`: Long,uniffi_out_err: Pointer,
    ): Float
    external fun ffi_zeex_uniffi_rust_future_poll_f64(`handle`: Long,`callback`: UniffiRustFutureContinuationCallback,`callbackData`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_cancel_f64(`handle`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_free_f64(`handle`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_complete_f64(`handle`: Long,uniffi_out_err: Pointer,
    ): Double
    external fun ffi_zeex_uniffi_rust_future_poll_rust_buffer(`handle`: Long,`callback`: UniffiRustFutureContinuationCallback,`callbackData`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_cancel_rust_buffer(`handle`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_free_rust_buffer(`handle`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_complete_rust_buffer(`handle`: Long,uniffi_out_err: Pointer,
    ): RustBuffer.ByValue
    external fun ffi_zeex_uniffi_rust_future_poll_void(`handle`: Long,`callback`: UniffiRustFutureContinuationCallback,`callbackData`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_cancel_void(`handle`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_free_void(`handle`: Long,
    ): Unit
    external fun ffi_zeex_uniffi_rust_future_complete_void(`handle`: Long,uniffi_out_err: Pointer,
    ): Unit

}

private fun uniffiCheckContractApiVersion(lib: IntegrityCheckingUniffiLib) {

    val bindings_contract_version = 33

    val scaffolding_contract_version = lib.ffi_zeex_uniffi_uniffi_contract_version()
    if (bindings_contract_version != scaffolding_contract_version) {
        throw RuntimeException("UniFFI contract version mismatch: try cleaning and rebuilding your project")
    }
}
@Suppress("UNUSED_PARAMETER")
private fun uniffiCheckApiChecksums(lib: IntegrityCheckingUniffiLib) {
    if ((lib.uniffi_zeex_uniffi_checksum_func_contract_version() and 0xFFFF) != 48563) {
        throw RuntimeException("UniFFI API checksum mismatch: try cleaning and rebuilding your project")
    }
    if ((lib.uniffi_zeex_uniffi_checksum_func_default_pc_access_transport_settings() and 0xFFFF) != 52620) {
        throw RuntimeException("UniFFI API checksum mismatch: try cleaning and rebuilding your project")
    }
    if ((lib.uniffi_zeex_uniffi_checksum_func_dispatch_core_command() and 0xFFFF) != 32992) {
        throw RuntimeException("UniFFI API checksum mismatch: try cleaning and rebuilding your project")
    }
    if ((lib.uniffi_zeex_uniffi_checksum_func_validate_pc_access_transport_settings() and 0xFFFF) != 36740) {
        throw RuntimeException("UniFFI API checksum mismatch: try cleaning and rebuilding your project")
    }
    if ((lib.uniffi_zeex_uniffi_checksum_method_zeexpcaccessserver_ca_cert_der() and 0xFFFF) != 63949) {
        throw RuntimeException("UniFFI API checksum mismatch: try cleaning and rebuilding your project")
    }
    if ((lib.uniffi_zeex_uniffi_checksum_method_zeexpcaccessserver_ca_sha256_fingerprint() and 0xFFFF) != 32016) {
        throw RuntimeException("UniFFI API checksum mismatch: try cleaning and rebuilding your project")
    }
    if ((lib.uniffi_zeex_uniffi_checksum_method_zeexpcaccessserver_disable() and 0xFFFF) != 50958) {
        throw RuntimeException("UniFFI API checksum mismatch: try cleaning and rebuilding your project")
    }
    if ((lib.uniffi_zeex_uniffi_checksum_method_zeexpcaccessserver_enable() and 0xFFFF) != 14067) {
        throw RuntimeException("UniFFI API checksum mismatch: try cleaning and rebuilding your project")
    }
    if ((lib.uniffi_zeex_uniffi_checksum_method_zeexpcaccessserver_enable_ephemeral() and 0xFFFF) != 10603) {
        throw RuntimeException("UniFFI API checksum mismatch: try cleaning and rebuilding your project")
    }
    if ((lib.uniffi_zeex_uniffi_checksum_method_zeexpcaccessserver_execute_command() and 0xFFFF) != 54436) {
        throw RuntimeException("UniFFI API checksum mismatch: try cleaning and rebuilding your project")
    }
    if ((lib.uniffi_zeex_uniffi_checksum_method_zeexpcaccessserver_leaf_sha256_fingerprint() and 0xFFFF) != 49521) {
        throw RuntimeException("UniFFI API checksum mismatch: try cleaning and rebuilding your project")
    }
    if ((lib.uniffi_zeex_uniffi_checksum_method_zeexpcaccessserver_local_addr() and 0xFFFF) != 14488) {
        throw RuntimeException("UniFFI API checksum mismatch: try cleaning and rebuilding your project")
    }
    if ((lib.uniffi_zeex_uniffi_checksum_method_zeexpcaccessserver_on_network_changed() and 0xFFFF) != 62013) {
        throw RuntimeException("UniFFI API checksum mismatch: try cleaning and rebuilding your project")
    }
    if ((lib.uniffi_zeex_uniffi_checksum_method_zeexcoreruntime_execute() and 0xFFFF) != 64125) {
        throw RuntimeException("UniFFI API checksum mismatch: try cleaning and rebuilding your project")
    }
    if ((lib.uniffi_zeex_uniffi_checksum_constructor_zeexpcaccessserver_open() and 0xFFFF) != 8824) {
        throw RuntimeException("UniFFI API checksum mismatch: try cleaning and rebuilding your project")
    }
    if ((lib.uniffi_zeex_uniffi_checksum_constructor_zeexcoreruntime_open() and 0xFFFF) != 58952) {
        throw RuntimeException("UniFFI API checksum mismatch: try cleaning and rebuilding your project")
    }
}

public fun uniffiEnsureInitialized() {

    IntegrityCheckingUniffiLib.ensureInitialized()
    UniffiLib.ensureInitialized()
}

interface Disposable {
    fun destroy()
    companion object {
        fun destroy(vararg args: Any?) {
            for (arg in args) {
                when (arg) {
                    is Disposable -> arg.destroy()
                    is ArrayList<*> -> {
                        for (idx in arg.indices) {
                            val element = arg[idx]
                            if (element is Disposable) {
                                element.destroy()
                            }
                        }
                    }
                    is Map<*, *> -> {
                        for (element in arg.values) {
                            if (element is Disposable) {
                                element.destroy()
                            }
                        }
                    }
                    is Iterable<*> -> {
                        for (element in arg) {
                            if (element is Disposable) {
                                element.destroy()
                            }
                        }
                    }
                }
            }
        }
    }
}

inline fun <T : Disposable?, R> T.use(block: (T) -> R) =
    try {
        block(this)
    } finally {
        try {

            this?.destroy()
        } catch (e: Throwable) {

        }
    }

object UniffiWithHandle

object NoHandle

interface UniffiCleaner {
    interface Cleanable {
        fun clean()
    }

    fun register(value: Any, cleanUpTask: Runnable): UniffiCleaner.Cleanable

    companion object
}

private class UniffiJnaCleaner : UniffiCleaner {
    private val cleaner = com.sun.jna.internal.Cleaner.getCleaner()

    override fun register(value: Any, cleanUpTask: Runnable): UniffiCleaner.Cleanable =
        UniffiJnaCleanable(cleaner.register(value, cleanUpTask))
}

private class UniffiJnaCleanable(
    private val cleanable: com.sun.jna.internal.Cleaner.Cleanable,
) : UniffiCleaner.Cleanable {
    override fun clean() = cleanable.clean()
}

private fun UniffiCleaner.Companion.create(): UniffiCleaner =
    try {

        java.lang.Class.forName("java.lang.ref.Cleaner")
        JavaLangRefCleaner()
    } catch (e: ClassNotFoundException) {

        UniffiJnaCleaner()
    }

private class JavaLangRefCleaner : UniffiCleaner {
    val cleaner = java.lang.ref.Cleaner.create()

    override fun register(value: Any, cleanUpTask: Runnable): UniffiCleaner.Cleanable =
        JavaLangRefCleanable(cleaner.register(value, cleanUpTask))
}

private class JavaLangRefCleanable(
    val cleanable: java.lang.ref.Cleaner.Cleanable
) : UniffiCleaner.Cleanable {
    override fun clean() = cleanable.clean()
}

public object FfiConverterString: FfiConverter<String, RustBuffer.ByValue> {

    override fun lift(value: RustBuffer.ByValue): String {
        try {
            val byteArr = ByteArray(value.len.toInt())
            checkNotNull(value.asByteBuffer()).get(byteArr)
            return byteArr.toString(Charsets.UTF_8)
        } finally {
            RustBuffer.free(value)
        }
    }

    override fun read(buf: ByteBuffer): String {
        val len = buf.getInt()
        val byteArr = ByteArray(len)
        buf.get(byteArr)
        return byteArr.toString(Charsets.UTF_8)
    }

    fun toUtf8(value: String): ByteBuffer {

        return Charsets.UTF_8.newEncoder().run {
            onMalformedInput(CodingErrorAction.REPORT)
            encode(CharBuffer.wrap(value))
        }
    }

    override fun lower(value: String): RustBuffer.ByValue {
        val byteBuf = toUtf8(value)

        val rbuf = RustBuffer.alloc(byteBuf.limit().toULong())
        checkNotNull(rbuf.asByteBuffer()).put(byteBuf)
        return rbuf
    }

    override fun allocationSize(value: String): ULong {
        val sizeForLength = 4UL
        val sizeForString = value.length.toULong() * 3UL
        return sizeForLength + sizeForString
    }

    override fun write(value: String, buf: ByteBuffer) {
        val byteBuf = toUtf8(value)
        buf.putInt(byteBuf.limit())
        buf.put(byteBuf)
    }
}

public object FfiConverterByteArray: FfiConverterRustBuffer<ByteArray> {
    override fun read(buf: ByteBuffer): ByteArray {
        val len = buf.getInt()
        val byteArr = ByteArray(len)
        buf.get(byteArr)
        return byteArr
    }
    override fun allocationSize(value: ByteArray): ULong {
        return 4UL + value.size.toULong()
    }
    override fun write(value: ByteArray, buf: ByteBuffer) {
        buf.putInt(value.size)
        buf.put(value)
    }
}

public interface ZeexCoreRuntimeInterface {

    fun `execute`(`command`: CoreCommand): CoreEvent

    companion object
}

open class ZeexCoreRuntime: Disposable, AutoCloseable, ZeexCoreRuntimeInterface
{

    @Suppress("UNUSED_PARAMETER")

    constructor(withHandle: UniffiWithHandle, handle: Long) {
        this.handle = handle
        this.cleanable = UniffiLib.CLEANER.register(this, UniffiCleanAction(handle))
    }

    @Suppress("UNUSED_PARAMETER")
    constructor(noHandle: NoHandle) {
        this.handle = 0
        this.cleanable = null
    }

    protected val handle: Long
    protected val cleanable: UniffiCleaner.Cleanable?

    private val wasDestroyed = AtomicBoolean(false)
    private val callCounter = AtomicLong(1)

    val uniffiIsDestroyed: Boolean get() = wasDestroyed.get()

    override fun destroy() {

        if (this.wasDestroyed.compareAndSet(false, true)) {

            if (this.callCounter.decrementAndGet() == 0L) {
                cleanable?.clean()
            }
        }
    }

    @Synchronized
    override fun close() {
        this.destroy()
    }

    internal inline fun <R> callWithHandle(block: (handle: Long) -> R): R {

        do {
            val c = this.callCounter.get()
            if (c == 0L) {
                throw IllegalStateException("${this.javaClass.simpleName} object has already been destroyed")
            }
            if (c == Long.MAX_VALUE) {
                throw IllegalStateException("${this.javaClass.simpleName} call counter would overflow")
            }
        } while (! this.callCounter.compareAndSet(c, c + 1L))

        try {
            return block(this.uniffiCloneHandle())
        } finally {

            if (this.callCounter.decrementAndGet() == 0L) {
                cleanable?.clean()
            }
        }
    }

    private class UniffiCleanAction(private val handle: Long) : Runnable {
        override fun run() {
            if (handle == 0.toLong()) {

                return;
            }
            uniffiRustCall { status ->
                UniffiLib.uniffi_zeex_uniffi_fn_free_zeexcoreruntime(handle, status)
            }
        }
    }

    fun uniffiCloneHandle(): Long {
        if (handle == 0.toLong()) {
            throw InternalException("uniffiCloneHandle() called on NoHandle object");
        }
        return uniffiRustCall() { status ->
            UniffiLib.uniffi_zeex_uniffi_fn_clone_zeexcoreruntime(handle, status).also {

                java.lang.ref.Reference.reachabilityFence(this)
            }
        }
    }

    @Throws(ZeexException::class)override fun `execute`(`command`: CoreCommand): CoreEvent {
            return FfiConverterTypeCoreEvent.lift(
    callWithHandle {
    uniffiRustCallWithError(ZeexExceptionExternalErrorHandler) { _status ->
    UniffiLib.uniffi_zeex_uniffi_fn_method_zeexcoreruntime_execute(
        it,

        FfiConverterTypeCoreCommand.lower(`command`),_status)
}
    }
    )
    }

    companion object {

    @Throws(ZeexException::class) fun `open`(`storageRoot`: kotlin.String): ZeexCoreRuntime {
            return FfiConverterTypeZeexCoreRuntime.lift(
    uniffiRustCallWithError(ZeexExceptionExternalErrorHandler) { _status ->
    UniffiLib.uniffi_zeex_uniffi_fn_constructor_zeexcoreruntime_open(

        FfiConverterString.lower(`storageRoot`),_status)
}
    )
    }

    }

}

public object FfiConverterTypeZeexCoreRuntime: FfiConverter<ZeexCoreRuntime, Long> {
    override fun lower(value: ZeexCoreRuntime): Long {
        return value.uniffiCloneHandle()
    }

    override fun lift(value: Long): ZeexCoreRuntime {
        return ZeexCoreRuntime(UniffiWithHandle, value)
    }

    override fun read(buf: ByteBuffer): ZeexCoreRuntime {
        return lift(buf.getLong())
    }

    override fun allocationSize(value: ZeexCoreRuntime) = 8UL

    override fun write(value: ZeexCoreRuntime, buf: ByteBuffer) {
        buf.putLong(lower(value))
    }
}

public interface ZeexPcAccessServerInterface {

    fun `caCertDer`(): kotlin.ByteArray

    fun `caSha256Fingerprint`(): kotlin.String

    fun `disable`(): PcAccessTransportSettings

    fun `enable`(`networkKey`: kotlin.String, `localIps`: List<kotlin.String>): PcAccessTransportSettings

    fun `enableEphemeral`(`networkKey`: kotlin.String, `localIps`: List<kotlin.String>): PcAccessTransportSettings

    fun `executeCommand`(`command`: CoreCommand): CoreEvent

    fun `leafSha256Fingerprint`(): kotlin.String?

    fun `localAddr`(): kotlin.String?

    fun `onNetworkChanged`(`networkKey`: kotlin.String, `localIps`: List<kotlin.String>): PcAccessTransportSettings

    companion object
}

open class ZeexPcAccessServer: Disposable, AutoCloseable, ZeexPcAccessServerInterface
{

    @Suppress("UNUSED_PARAMETER")

    constructor(withHandle: UniffiWithHandle, handle: Long) {
        this.handle = handle
        this.cleanable = UniffiLib.CLEANER.register(this, UniffiCleanAction(handle))
    }

    @Suppress("UNUSED_PARAMETER")
    constructor(noHandle: NoHandle) {
        this.handle = 0
        this.cleanable = null
    }

    protected val handle: Long
    protected val cleanable: UniffiCleaner.Cleanable?

    private val wasDestroyed = AtomicBoolean(false)
    private val callCounter = AtomicLong(1)

    val uniffiIsDestroyed: Boolean get() = wasDestroyed.get()

    override fun destroy() {

        if (this.wasDestroyed.compareAndSet(false, true)) {

            if (this.callCounter.decrementAndGet() == 0L) {
                cleanable?.clean()
            }
        }
    }

    @Synchronized
    override fun close() {
        this.destroy()
    }

    internal inline fun <R> callWithHandle(block: (handle: Long) -> R): R {

        do {
            val c = this.callCounter.get()
            if (c == 0L) {
                throw IllegalStateException("${this.javaClass.simpleName} object has already been destroyed")
            }
            if (c == Long.MAX_VALUE) {
                throw IllegalStateException("${this.javaClass.simpleName} call counter would overflow")
            }
        } while (! this.callCounter.compareAndSet(c, c + 1L))

        try {
            return block(this.uniffiCloneHandle())
        } finally {

            if (this.callCounter.decrementAndGet() == 0L) {
                cleanable?.clean()
            }
        }
    }

    private class UniffiCleanAction(private val handle: Long) : Runnable {
        override fun run() {
            if (handle == 0.toLong()) {

                return;
            }
            uniffiRustCall { status ->
                UniffiLib.uniffi_zeex_uniffi_fn_free_zeexpcaccessserver(handle, status)
            }
        }
    }

    fun uniffiCloneHandle(): Long {
        if (handle == 0.toLong()) {
            throw InternalException("uniffiCloneHandle() called on NoHandle object");
        }
        return uniffiRustCall() { status ->
            UniffiLib.uniffi_zeex_uniffi_fn_clone_zeexpcaccessserver(handle, status).also {

                java.lang.ref.Reference.reachabilityFence(this)
            }
        }
    }

    override fun `caCertDer`(): kotlin.ByteArray {
            return FfiConverterByteArray.lift(
    callWithHandle {
    uniffiRustCall() { _status ->
    UniffiLib.uniffi_zeex_uniffi_fn_method_zeexpcaccessserver_ca_cert_der(
        it,
        _status)
}
    }
    )
    }

    override fun `caSha256Fingerprint`(): kotlin.String {
            return FfiConverterString.lift(
    callWithHandle {
    uniffiRustCall() { _status ->
    UniffiLib.uniffi_zeex_uniffi_fn_method_zeexpcaccessserver_ca_sha256_fingerprint(
        it,
        _status)
}
    }
    )
    }

    override fun `disable`(): PcAccessTransportSettings {
            return FfiConverterTypePcAccessTransportSettings.lift(
    callWithHandle {
    uniffiRustCall() { _status ->
    UniffiLib.uniffi_zeex_uniffi_fn_method_zeexpcaccessserver_disable(
        it,
        _status)
}
    }
    )
    }

    @Throws(ZeexException::class)override fun `enable`(`networkKey`: kotlin.String, `localIps`: List<kotlin.String>): PcAccessTransportSettings {
            return FfiConverterTypePcAccessTransportSettings.lift(
    callWithHandle {
    uniffiRustCallWithError(ZeexExceptionExternalErrorHandler) { _status ->
    UniffiLib.uniffi_zeex_uniffi_fn_method_zeexpcaccessserver_enable(
        it,

        FfiConverterString.lower(`networkKey`),
        FfiConverterSequenceString.lower(`localIps`),_status)
}
    }
    )
    }

    @Throws(ZeexException::class)override fun `enableEphemeral`(`networkKey`: kotlin.String, `localIps`: List<kotlin.String>): PcAccessTransportSettings {
            return FfiConverterTypePcAccessTransportSettings.lift(
    callWithHandle {
    uniffiRustCallWithError(ZeexExceptionExternalErrorHandler) { _status ->
    UniffiLib.uniffi_zeex_uniffi_fn_method_zeexpcaccessserver_enable_ephemeral(
        it,

        FfiConverterString.lower(`networkKey`),
        FfiConverterSequenceString.lower(`localIps`),_status)
}
    }
    )
    }

    @Throws(ZeexException::class)override fun `executeCommand`(`command`: CoreCommand): CoreEvent {
            return FfiConverterTypeCoreEvent.lift(
    callWithHandle {
    uniffiRustCallWithError(ZeexExceptionExternalErrorHandler) { _status ->
    UniffiLib.uniffi_zeex_uniffi_fn_method_zeexpcaccessserver_execute_command(
        it,

        FfiConverterTypeCoreCommand.lower(`command`),_status)
}
    }
    )
    }

    override fun `leafSha256Fingerprint`(): kotlin.String? {
            return FfiConverterOptionalString.lift(
    callWithHandle {
    uniffiRustCall() { _status ->
    UniffiLib.uniffi_zeex_uniffi_fn_method_zeexpcaccessserver_leaf_sha256_fingerprint(
        it,
        _status)
}
    }
    )
    }

    override fun `localAddr`(): kotlin.String? {
            return FfiConverterOptionalString.lift(
    callWithHandle {
    uniffiRustCall() { _status ->
    UniffiLib.uniffi_zeex_uniffi_fn_method_zeexpcaccessserver_local_addr(
        it,
        _status)
}
    }
    )
    }

    @Throws(ZeexException::class)override fun `onNetworkChanged`(`networkKey`: kotlin.String, `localIps`: List<kotlin.String>): PcAccessTransportSettings {
            return FfiConverterTypePcAccessTransportSettings.lift(
    callWithHandle {
    uniffiRustCallWithError(ZeexExceptionExternalErrorHandler) { _status ->
    UniffiLib.uniffi_zeex_uniffi_fn_method_zeexpcaccessserver_on_network_changed(
        it,

        FfiConverterString.lower(`networkKey`),
        FfiConverterSequenceString.lower(`localIps`),_status)
}
    }
    )
    }

    companion object {

    @Throws(ZeexException::class) fun `open`(`stateDir`: kotlin.String, `storageRoot`: kotlin.String): ZeexPcAccessServer {
            return FfiConverterTypeZeexPcAccessServer.lift(
    uniffiRustCallWithError(ZeexExceptionExternalErrorHandler) { _status ->
    UniffiLib.uniffi_zeex_uniffi_fn_constructor_zeexpcaccessserver_open(

        FfiConverterString.lower(`stateDir`),
        FfiConverterString.lower(`storageRoot`),_status)
}
    )
    }

    }

}

public object FfiConverterTypeZeexPcAccessServer: FfiConverter<ZeexPcAccessServer, Long> {
    override fun lower(value: ZeexPcAccessServer): Long {
        return value.uniffiCloneHandle()
    }

    override fun lift(value: Long): ZeexPcAccessServer {
        return ZeexPcAccessServer(UniffiWithHandle, value)
    }

    override fun read(buf: ByteBuffer): ZeexPcAccessServer {
        return lift(buf.getLong())
    }

    override fun allocationSize(value: ZeexPcAccessServer) = 8UL

    override fun write(value: ZeexPcAccessServer, buf: ByteBuffer) {
        buf.putLong(lower(value))
    }
}

public object FfiConverterOptionalString: FfiConverterRustBuffer<kotlin.String?> {
    override fun read(buf: ByteBuffer): kotlin.String? {
        if (buf.get().toInt() == 0) {
            return null
        }
        return FfiConverterString.read(buf)
    }

    override fun allocationSize(value: kotlin.String?): ULong {
        if (value == null) {
            return 1UL
        } else {
            return 1UL + FfiConverterString.allocationSize(value)
        }
    }

    override fun write(value: kotlin.String?, buf: ByteBuffer) {
        if (value == null) {
            buf.put(0)
        } else {
            buf.put(1)
            FfiConverterString.write(value, buf)
        }
    }
}

public object FfiConverterSequenceString: FfiConverterRustBuffer<List<kotlin.String>> {
    override fun read(buf: ByteBuffer): List<kotlin.String> {
        val len = buf.getInt()
        return List<kotlin.String>(len) {
            FfiConverterString.read(buf)
        }
    }

    override fun allocationSize(value: List<kotlin.String>): ULong {
        val sizeForLength = 4UL
        val sizeForItems = value.map { FfiConverterString.allocationSize(it) }.sum()
        return sizeForLength + sizeForItems
    }

    override fun write(value: List<kotlin.String>, buf: ByteBuffer) {
        buf.putInt(value.size)
        value.iterator().forEach {
            FfiConverterString.write(it, buf)
        }
    }
}

object ZeexExceptionExternalErrorHandler : UniffiRustCallStatusErrorHandler<ZeexException> {
    override fun lift(error_buf: RustBuffer.ByValue): ZeexException =
        com.zeex.core.uniffi.contracts.ZeexException.ErrorHandler.lift(
            RustBufferZeexError.ByValue().apply {
                capacity = error_buf.capacity
                len = error_buf.len
                data = error_buf.data
            }
        )
} fun `contractVersion`(): ContractVersion {
            return FfiConverterTypeContractVersion.lift(
    uniffiRustCall() { _status ->
    UniffiLib.uniffi_zeex_uniffi_fn_func_contract_version(

        _status)
}
    )
    }

 fun `defaultPcAccessTransportSettings`(): PcAccessTransportSettings {
            return FfiConverterTypePcAccessTransportSettings.lift(
    uniffiRustCall() { _status ->
    UniffiLib.uniffi_zeex_uniffi_fn_func_default_pc_access_transport_settings(

        _status)
}
    )
    }

    @Throws(ZeexException::class) fun `dispatchCoreCommand`(`command`: CoreCommand): CoreEvent {
            return FfiConverterTypeCoreEvent.lift(
    uniffiRustCallWithError(ZeexExceptionExternalErrorHandler) { _status ->
    UniffiLib.uniffi_zeex_uniffi_fn_func_dispatch_core_command(

        FfiConverterTypeCoreCommand.lower(`command`),_status)
}
    )
    }

    @Throws(ZeexException::class) fun `validatePcAccessTransportSettings`(`settings`: PcAccessTransportSettings)
        =
    uniffiRustCallWithError(ZeexExceptionExternalErrorHandler) { _status ->
    UniffiLib.uniffi_zeex_uniffi_fn_func_validate_pc_access_transport_settings(

        FfiConverterTypePcAccessTransportSettings.lower(`settings`),_status)
}
