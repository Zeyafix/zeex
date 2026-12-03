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
    external fun ffi_zeex_uniffi_uniffi_contract_version(
    ): Int

}

internal object UniffiLib {

    init {
        Native.register(UniffiLib::class.java, findLibraryName(componentName = "zeex_uniffi"))
        uniffiEnsureInitialized()

    }

    internal fun ensureInitialized() = Unit
    external fun uniffi_zeex_uniffi_fn_func_contract_version(uniffi_out_err: Pointer,
    ): RustBuffer.ByValue
    external fun uniffi_zeex_uniffi_fn_func_default_pc_access_transport_settings(uniffi_out_err: Pointer,
    ): RustBuffer.ByValue
    external fun uniffi_zeex_uniffi_fn_func_dispatch_core_command(`command`: RustBuffer.ByValue,uniffi_out_err: Pointer,
    ): RustBuffer.ByValue
    external fun uniffi_zeex_uniffi_fn_func_validate_pc_access_transport_settings(`settings`: RustBuffer.ByValue,uniffi_out_err: Pointer,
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
    if ((lib.uniffi_zeex_uniffi_checksum_func_contract_version() and 0xFFFF) != 20503) {
        throw RuntimeException("UniFFI API checksum mismatch: try cleaning and rebuilding your project")
    }
    if ((lib.uniffi_zeex_uniffi_checksum_func_default_pc_access_transport_settings() and 0xFFFF) != 40833) {
        throw RuntimeException("UniFFI API checksum mismatch: try cleaning and rebuilding your project")
    }
    if ((lib.uniffi_zeex_uniffi_checksum_func_dispatch_core_command() and 0xFFFF) != 10963) {
        throw RuntimeException("UniFFI API checksum mismatch: try cleaning and rebuilding your project")
    }
    if ((lib.uniffi_zeex_uniffi_checksum_func_validate_pc_access_transport_settings() and 0xFFFF) != 16269) {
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

public object FfiConverterUShort: FfiConverter<UShort, Short> {
    override fun lift(value: Short): UShort {
        return value.toUShort()
    }

    fun lift(value: Int): UShort {
        return value.toUShort()
    }

    override fun read(buf: ByteBuffer): UShort {
        return lift(buf.getShort())
    }

    override fun lower(value: UShort): Short {
        return value.toShort()
    }

    override fun allocationSize(value: UShort) = 2UL

    override fun write(value: UShort, buf: ByteBuffer) {
        buf.putShort(value.toShort())
    }
}

public object FfiConverterUInt: FfiConverter<UInt, Int> {
    override fun lift(value: Int): UInt {
        return value.toUInt()
    }

    override fun read(buf: ByteBuffer): UInt {
        return lift(buf.getInt())
    }

    override fun lower(value: UInt): Int {
        return value.toInt()
    }

    override fun allocationSize(value: UInt) = 4UL

    override fun write(value: UInt, buf: ByteBuffer) {
        buf.putInt(value.toInt())
    }
}

public object FfiConverterBoolean: FfiConverter<Boolean, Byte> {
    override fun lift(value: Byte): Boolean {
        return value.toInt() != 0
    }

    override fun read(buf: ByteBuffer): Boolean {
        return lift(buf.get())
    }

    override fun lower(value: Boolean): Byte {
        return if (value) 1.toByte() else 0.toByte()
    }

    override fun allocationSize(value: Boolean) = 1UL

    override fun write(value: Boolean, buf: ByteBuffer) {
        buf.put(lower(value))
    }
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

data class ConflictResolution (
    var `policy`: ConflictPolicy
    ,
    var `applyToAll`: kotlin.Boolean

){

    companion object
}

public object FfiConverterTypeConflictResolution: FfiConverterRustBuffer<ConflictResolution> {
    override fun read(buf: ByteBuffer): ConflictResolution {
        return ConflictResolution(
            FfiConverterTypeConflictPolicy.read(buf),
            FfiConverterBoolean.read(buf),
        )
    }

    override fun allocationSize(value: ConflictResolution) = (
            FfiConverterTypeConflictPolicy.allocationSize(value.`policy`) +
            FfiConverterBoolean.allocationSize(value.`applyToAll`)
    )

    override fun write(value: ConflictResolution, buf: ByteBuffer) {
            FfiConverterTypeConflictPolicy.write(value.`policy`, buf)
            FfiConverterBoolean.write(value.`applyToAll`, buf)
    }
}

data class ContractVersion (
    var `major`: kotlin.UInt
    ,
    var `minor`: kotlin.UInt
    ,
    var `patch`: kotlin.UInt

){

    companion object
}

public object FfiConverterTypeContractVersion: FfiConverterRustBuffer<ContractVersion> {
    override fun read(buf: ByteBuffer): ContractVersion {
        return ContractVersion(
            FfiConverterUInt.read(buf),
            FfiConverterUInt.read(buf),
            FfiConverterUInt.read(buf),
        )
    }

    override fun allocationSize(value: ContractVersion) = (
            FfiConverterUInt.allocationSize(value.`major`) +
            FfiConverterUInt.allocationSize(value.`minor`) +
            FfiConverterUInt.allocationSize(value.`patch`)
    )

    override fun write(value: ContractVersion, buf: ByteBuffer) {
            FfiConverterUInt.write(value.`major`, buf)
            FfiConverterUInt.write(value.`minor`, buf)
            FfiConverterUInt.write(value.`patch`, buf)
    }
}

data class PcAccessTransportSettings (
    var `securityMode`: TransportSecurityMode
    ,
    var `bindHost`: kotlin.String
    ,
    var `port`: kotlin.UShort
    ,
    var `allowHttpOverrideAcknowledged`: kotlin.Boolean
    ,
    var `autoResetHttpToTlsOnDisable`: kotlin.Boolean
    ,
    var `autoResetHttpToTlsOnNetworkChange`: kotlin.Boolean

){

    companion object
}

public object FfiConverterTypePcAccessTransportSettings: FfiConverterRustBuffer<PcAccessTransportSettings> {
    override fun read(buf: ByteBuffer): PcAccessTransportSettings {
        return PcAccessTransportSettings(
            FfiConverterTypeTransportSecurityMode.read(buf),
            FfiConverterString.read(buf),
            FfiConverterUShort.read(buf),
            FfiConverterBoolean.read(buf),
            FfiConverterBoolean.read(buf),
            FfiConverterBoolean.read(buf),
        )
    }

    override fun allocationSize(value: PcAccessTransportSettings) = (
            FfiConverterTypeTransportSecurityMode.allocationSize(value.`securityMode`) +
            FfiConverterString.allocationSize(value.`bindHost`) +
            FfiConverterUShort.allocationSize(value.`port`) +
            FfiConverterBoolean.allocationSize(value.`allowHttpOverrideAcknowledged`) +
            FfiConverterBoolean.allocationSize(value.`autoResetHttpToTlsOnDisable`) +
            FfiConverterBoolean.allocationSize(value.`autoResetHttpToTlsOnNetworkChange`)
    )

    override fun write(value: PcAccessTransportSettings, buf: ByteBuffer) {
            FfiConverterTypeTransportSecurityMode.write(value.`securityMode`, buf)
            FfiConverterString.write(value.`bindHost`, buf)
            FfiConverterUShort.write(value.`port`, buf)
            FfiConverterBoolean.write(value.`allowHttpOverrideAcknowledged`, buf)
            FfiConverterBoolean.write(value.`autoResetHttpToTlsOnDisable`, buf)
            FfiConverterBoolean.write(value.`autoResetHttpToTlsOnNetworkChange`, buf)
    }
}

data class SessionId (
    var `value`: kotlin.String

){

    companion object
}

public object FfiConverterTypeSessionId: FfiConverterRustBuffer<SessionId> {
    override fun read(buf: ByteBuffer): SessionId {
        return SessionId(
            FfiConverterString.read(buf),
        )
    }

    override fun allocationSize(value: SessionId) = (
            FfiConverterString.allocationSize(value.`value`)
    )

    override fun write(value: SessionId, buf: ByteBuffer) {
            FfiConverterString.write(value.`value`, buf)
    }
}

data class TabId (
    var `value`: kotlin.String

){

    companion object
}

public object FfiConverterTypeTabId: FfiConverterRustBuffer<TabId> {
    override fun read(buf: ByteBuffer): TabId {
        return TabId(
            FfiConverterString.read(buf),
        )
    }

    override fun allocationSize(value: TabId) = (
            FfiConverterString.allocationSize(value.`value`)
    )

    override fun write(value: TabId, buf: ByteBuffer) {
            FfiConverterString.write(value.`value`, buf)
    }
}

enum class ConflictPolicy {

    OVERWRITE,
    SKIP,
    RENAME;

    companion object
}

public object FfiConverterTypeConflictPolicy: FfiConverterRustBuffer<ConflictPolicy> {
    override fun read(buf: ByteBuffer) = try {
        ConflictPolicy.values()[buf.getInt() - 1]
    } catch (e: IndexOutOfBoundsException) {
        throw RuntimeException("invalid enum value, something is very wrong!!", e)
    }

    override fun allocationSize(value: ConflictPolicy) = 4UL

    override fun write(value: ConflictPolicy, buf: ByteBuffer) {
        buf.putInt(value.ordinal + 1)
    }
}

enum class ContextAction {

    OPEN,
    CREATE_DIRECTORY,
    CREATE_FILE,
    COPY,
    MOVE,
    RENAME,
    DELETE,
    EDIT_TEXT,
    EDIT_IMAGE,
    OPEN_IN_NEW_TAB,
    CLOSE_TAB,
    RESTORE;

    companion object
}

public object FfiConverterTypeContextAction: FfiConverterRustBuffer<ContextAction> {
    override fun read(buf: ByteBuffer) = try {
        ContextAction.values()[buf.getInt() - 1]
    } catch (e: IndexOutOfBoundsException) {
        throw RuntimeException("invalid enum value, something is very wrong!!", e)
    }

    override fun allocationSize(value: ContextAction) = 4UL

    override fun write(value: ContextAction, buf: ByteBuffer) {
        buf.putInt(value.ordinal + 1)
    }
}

sealed class CoreCommand {

    object GetContractVersion : CoreCommand()

    data class OpenTab(
        val `sessionId`: com.zeex.core.uniffi.SessionId,
        val `path`: kotlin.String) : CoreCommand()

    {

        companion object
    }

    data class CloseTab(
        val `sessionId`: com.zeex.core.uniffi.SessionId,
        val `tabId`: com.zeex.core.uniffi.TabId) : CoreCommand()

    {

        companion object
    }

    data class ListDirectory(
        val `sessionId`: com.zeex.core.uniffi.SessionId,
        val `tabId`: com.zeex.core.uniffi.TabId,
        val `path`: kotlin.String) : CoreCommand()

    {

        companion object
    }

    data class ResolveConflict(
        val `sessionId`: com.zeex.core.uniffi.SessionId,
        val `resolution`: com.zeex.core.uniffi.ConflictResolution) : CoreCommand()

    {

        companion object
    }

    data class UpdatePcAccessTransport(
        val `sessionId`: com.zeex.core.uniffi.SessionId,
        val `settings`: com.zeex.core.uniffi.PcAccessTransportSettings) : CoreCommand()

    {

        companion object
    }

    data class ResetPcAccessTransport(
        val `sessionId`: com.zeex.core.uniffi.SessionId) : CoreCommand()

    {

        companion object
    }

    companion object
}

public object FfiConverterTypeCoreCommand : FfiConverterRustBuffer<CoreCommand>{
    override fun read(buf: ByteBuffer): CoreCommand {
        return when(buf.getInt()) {
            1 -> CoreCommand.GetContractVersion
            2 -> CoreCommand.OpenTab(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterString.read(buf),
                )
            3 -> CoreCommand.CloseTab(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterTypeTabId.read(buf),
                )
            4 -> CoreCommand.ListDirectory(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterTypeTabId.read(buf),
                FfiConverterString.read(buf),
                )
            5 -> CoreCommand.ResolveConflict(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterTypeConflictResolution.read(buf),
                )
            6 -> CoreCommand.UpdatePcAccessTransport(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterTypePcAccessTransportSettings.read(buf),
                )
            7 -> CoreCommand.ResetPcAccessTransport(
                FfiConverterTypeSessionId.read(buf),
                )
            else -> throw RuntimeException("invalid enum value, something is very wrong!!")
        }
    }

    override fun allocationSize(value: CoreCommand): ULong = when(value) {
        is CoreCommand.GetContractVersion -> {

            (
                4UL
            )
        }
        is CoreCommand.OpenTab -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterString.allocationSize(value.`path`)
            )
        }
        is CoreCommand.CloseTab -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypeTabId.allocationSize(value.`tabId`)
            )
        }
        is CoreCommand.ListDirectory -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypeTabId.allocationSize(value.`tabId`)
                + FfiConverterString.allocationSize(value.`path`)
            )
        }
        is CoreCommand.ResolveConflict -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypeConflictResolution.allocationSize(value.`resolution`)
            )
        }
        is CoreCommand.UpdatePcAccessTransport -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypePcAccessTransportSettings.allocationSize(value.`settings`)
            )
        }
        is CoreCommand.ResetPcAccessTransport -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
            )
        }
    }

    override fun write(value: CoreCommand, buf: ByteBuffer) {
        when(value) {
            is CoreCommand.GetContractVersion -> {
                buf.putInt(1)
                Unit
            }
            is CoreCommand.OpenTab -> {
                buf.putInt(2)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterString.write(value.`path`, buf)
                Unit
            }
            is CoreCommand.CloseTab -> {
                buf.putInt(3)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypeTabId.write(value.`tabId`, buf)
                Unit
            }
            is CoreCommand.ListDirectory -> {
                buf.putInt(4)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypeTabId.write(value.`tabId`, buf)
                FfiConverterString.write(value.`path`, buf)
                Unit
            }
            is CoreCommand.ResolveConflict -> {
                buf.putInt(5)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypeConflictResolution.write(value.`resolution`, buf)
                Unit
            }
            is CoreCommand.UpdatePcAccessTransport -> {
                buf.putInt(6)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypePcAccessTransportSettings.write(value.`settings`, buf)
                Unit
            }
            is CoreCommand.ResetPcAccessTransport -> {
                buf.putInt(7)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                Unit
            }
        }.let {  }
    }
}

sealed class CoreEvent {

    data class ContractVersionReported(
        val `version`: com.zeex.core.uniffi.ContractVersion) : CoreEvent()

    {

        companion object
    }

    data class TabOpened(
        val `sessionId`: com.zeex.core.uniffi.SessionId,
        val `tabId`: com.zeex.core.uniffi.TabId,
        val `path`: kotlin.String) : CoreEvent()

    {

        companion object
    }

    data class TabClosed(
        val `sessionId`: com.zeex.core.uniffi.SessionId,
        val `tabId`: com.zeex.core.uniffi.TabId) : CoreEvent()

    {

        companion object
    }

    data class DirectoryListed(
        val `sessionId`: com.zeex.core.uniffi.SessionId,
        val `tabId`: com.zeex.core.uniffi.TabId,
        val `path`: kotlin.String,
        val `entryKinds`: List<com.zeex.core.uniffi.StorageEntryKind>) : CoreEvent()

    {

        companion object
    }

    data class ConflictResolved(
        val `sessionId`: com.zeex.core.uniffi.SessionId,
        val `resolution`: com.zeex.core.uniffi.ConflictResolution) : CoreEvent()

    {

        companion object
    }

    data class PcAccessTransportUpdated(
        val `sessionId`: com.zeex.core.uniffi.SessionId,
        val `settings`: com.zeex.core.uniffi.PcAccessTransportSettings) : CoreEvent()

    {

        companion object
    }

    data class CommandFailed(
        val `sessionId`: com.zeex.core.uniffi.SessionId?,
        val `error`: com.zeex.core.uniffi.ZeexException) : CoreEvent()

    {

        companion object
    }

    companion object
}

public object FfiConverterTypeCoreEvent : FfiConverterRustBuffer<CoreEvent>{
    override fun read(buf: ByteBuffer): CoreEvent {
        return when(buf.getInt()) {
            1 -> CoreEvent.ContractVersionReported(
                FfiConverterTypeContractVersion.read(buf),
                )
            2 -> CoreEvent.TabOpened(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterTypeTabId.read(buf),
                FfiConverterString.read(buf),
                )
            3 -> CoreEvent.TabClosed(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterTypeTabId.read(buf),
                )
            4 -> CoreEvent.DirectoryListed(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterTypeTabId.read(buf),
                FfiConverterString.read(buf),
                FfiConverterSequenceTypeStorageEntryKind.read(buf),
                )
            5 -> CoreEvent.ConflictResolved(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterTypeConflictResolution.read(buf),
                )
            6 -> CoreEvent.PcAccessTransportUpdated(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterTypePcAccessTransportSettings.read(buf),
                )
            7 -> CoreEvent.CommandFailed(
                FfiConverterOptionalTypeSessionId.read(buf),
                FfiConverterTypeZeexError.read(buf),
                )
            else -> throw RuntimeException("invalid enum value, something is very wrong!!")
        }
    }

    override fun allocationSize(value: CoreEvent): ULong = when(value) {
        is CoreEvent.ContractVersionReported -> {

            (
                4UL
                + FfiConverterTypeContractVersion.allocationSize(value.`version`)
            )
        }
        is CoreEvent.TabOpened -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypeTabId.allocationSize(value.`tabId`)
                + FfiConverterString.allocationSize(value.`path`)
            )
        }
        is CoreEvent.TabClosed -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypeTabId.allocationSize(value.`tabId`)
            )
        }
        is CoreEvent.DirectoryListed -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypeTabId.allocationSize(value.`tabId`)
                + FfiConverterString.allocationSize(value.`path`)
                + FfiConverterSequenceTypeStorageEntryKind.allocationSize(value.`entryKinds`)
            )
        }
        is CoreEvent.ConflictResolved -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypeConflictResolution.allocationSize(value.`resolution`)
            )
        }
        is CoreEvent.PcAccessTransportUpdated -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypePcAccessTransportSettings.allocationSize(value.`settings`)
            )
        }
        is CoreEvent.CommandFailed -> {

            (
                4UL
                + FfiConverterOptionalTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypeZeexError.allocationSize(value.`error`)
            )
        }
    }

    override fun write(value: CoreEvent, buf: ByteBuffer) {
        when(value) {
            is CoreEvent.ContractVersionReported -> {
                buf.putInt(1)
                FfiConverterTypeContractVersion.write(value.`version`, buf)
                Unit
            }
            is CoreEvent.TabOpened -> {
                buf.putInt(2)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypeTabId.write(value.`tabId`, buf)
                FfiConverterString.write(value.`path`, buf)
                Unit
            }
            is CoreEvent.TabClosed -> {
                buf.putInt(3)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypeTabId.write(value.`tabId`, buf)
                Unit
            }
            is CoreEvent.DirectoryListed -> {
                buf.putInt(4)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypeTabId.write(value.`tabId`, buf)
                FfiConverterString.write(value.`path`, buf)
                FfiConverterSequenceTypeStorageEntryKind.write(value.`entryKinds`, buf)
                Unit
            }
            is CoreEvent.ConflictResolved -> {
                buf.putInt(5)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypeConflictResolution.write(value.`resolution`, buf)
                Unit
            }
            is CoreEvent.PcAccessTransportUpdated -> {
                buf.putInt(6)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypePcAccessTransportSettings.write(value.`settings`, buf)
                Unit
            }
            is CoreEvent.CommandFailed -> {
                buf.putInt(7)
                FfiConverterOptionalTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypeZeexError.write(value.`error`, buf)
                Unit
            }
        }.let {  }
    }
}

enum class StorageEntryKind {

    FILE,
    DIRECTORY,
    SYMLINK;

    companion object
}

public object FfiConverterTypeStorageEntryKind: FfiConverterRustBuffer<StorageEntryKind> {
    override fun read(buf: ByteBuffer) = try {
        StorageEntryKind.values()[buf.getInt() - 1]
    } catch (e: IndexOutOfBoundsException) {
        throw RuntimeException("invalid enum value, something is very wrong!!", e)
    }

    override fun allocationSize(value: StorageEntryKind) = 4UL

    override fun write(value: StorageEntryKind, buf: ByteBuffer) {
        buf.putInt(value.ordinal + 1)
    }
}

enum class TransportSecurityMode {

    TLS,
    HTTP_TRUSTED_NETWORK;

    companion object
}

public object FfiConverterTypeTransportSecurityMode: FfiConverterRustBuffer<TransportSecurityMode> {
    override fun read(buf: ByteBuffer) = try {
        TransportSecurityMode.values()[buf.getInt() - 1]
    } catch (e: IndexOutOfBoundsException) {
        throw RuntimeException("invalid enum value, something is very wrong!!", e)
    }

    override fun allocationSize(value: TransportSecurityMode) = 4UL

    override fun write(value: TransportSecurityMode, buf: ByteBuffer) {
        buf.putInt(value.ordinal + 1)
    }
}

sealed class ZeexException: kotlin.Exception() {

    class InvalidIdentifier(

        val `field`: kotlin.String,

        val `reason`: kotlin.String
        ) : ZeexException() {
        override val message
            get() = "field=${ `field` }, reason=${ `reason` }"
    }

    class InvalidPath(

        val `path`: kotlin.String,

        val `reason`: kotlin.String
        ) : ZeexException() {
        override val message
            get() = "path=${ `path` }, reason=${ `reason` }"
    }

    class NotFound(

        val `path`: kotlin.String
        ) : ZeexException() {
        override val message
            get() = "path=${ `path` }"
    }

    class AlreadyExists(

        val `path`: kotlin.String
        ) : ZeexException() {
        override val message
            get() = "path=${ `path` }"
    }

    class PermissionDenied(

        val `path`: kotlin.String
        ) : ZeexException() {
        override val message
            get() = "path=${ `path` }"
    }

    class Conflict(

        val `path`: kotlin.String,

        val `policy`: ConflictPolicy
        ) : ZeexException() {
        override val message
            get() = "path=${ `path` }, policy=${ `policy` }"
    }

    class UnsupportedAction(

        val `action`: ContextAction
        ) : ZeexException() {
        override val message
            get() = "action=${ `action` }"
    }

    class TransportSecurityViolation(

        val `mode`: TransportSecurityMode,

        val `reason`: kotlin.String
        ) : ZeexException() {
        override val message
            get() = "mode=${ `mode` }, reason=${ `reason` }"
    }

    class Internal(

        val `detail`: kotlin.String
        ) : ZeexException() {
        override val message
            get() = "detail=${ `detail` }"
    }

    companion object ErrorHandler : UniffiRustCallStatusErrorHandler<ZeexException> {
        override fun lift(error_buf: RustBuffer.ByValue): ZeexException = FfiConverterTypeZeexError.lift(error_buf)
    }

}

public object FfiConverterTypeZeexError : FfiConverterRustBuffer<ZeexException> {
    override fun read(buf: ByteBuffer): ZeexException {

        return when(buf.getInt()) {
            1 -> ZeexException.InvalidIdentifier(
                FfiConverterString.read(buf),
                FfiConverterString.read(buf),
                )
            2 -> ZeexException.InvalidPath(
                FfiConverterString.read(buf),
                FfiConverterString.read(buf),
                )
            3 -> ZeexException.NotFound(
                FfiConverterString.read(buf),
                )
            4 -> ZeexException.AlreadyExists(
                FfiConverterString.read(buf),
                )
            5 -> ZeexException.PermissionDenied(
                FfiConverterString.read(buf),
                )
            6 -> ZeexException.Conflict(
                FfiConverterString.read(buf),
                FfiConverterTypeConflictPolicy.read(buf),
                )
            7 -> ZeexException.UnsupportedAction(
                FfiConverterTypeContextAction.read(buf),
                )
            8 -> ZeexException.TransportSecurityViolation(
                FfiConverterTypeTransportSecurityMode.read(buf),
                FfiConverterString.read(buf),
                )
            9 -> ZeexException.Internal(
                FfiConverterString.read(buf),
                )
            else -> throw RuntimeException("invalid error enum value, something is very wrong!!")
        }
    }

    override fun allocationSize(value: ZeexException): ULong {
        return when(value) {
            is ZeexException.InvalidIdentifier -> (

                4UL
                + FfiConverterString.allocationSize(value.`field`)
                + FfiConverterString.allocationSize(value.`reason`)
            )
            is ZeexException.InvalidPath -> (

                4UL
                + FfiConverterString.allocationSize(value.`path`)
                + FfiConverterString.allocationSize(value.`reason`)
            )
            is ZeexException.NotFound -> (

                4UL
                + FfiConverterString.allocationSize(value.`path`)
            )
            is ZeexException.AlreadyExists -> (

                4UL
                + FfiConverterString.allocationSize(value.`path`)
            )
            is ZeexException.PermissionDenied -> (

                4UL
                + FfiConverterString.allocationSize(value.`path`)
            )
            is ZeexException.Conflict -> (

                4UL
                + FfiConverterString.allocationSize(value.`path`)
                + FfiConverterTypeConflictPolicy.allocationSize(value.`policy`)
            )
            is ZeexException.UnsupportedAction -> (

                4UL
                + FfiConverterTypeContextAction.allocationSize(value.`action`)
            )
            is ZeexException.TransportSecurityViolation -> (

                4UL
                + FfiConverterTypeTransportSecurityMode.allocationSize(value.`mode`)
                + FfiConverterString.allocationSize(value.`reason`)
            )
            is ZeexException.Internal -> (

                4UL
                + FfiConverterString.allocationSize(value.`detail`)
            )
        }
    }

    override fun write(value: ZeexException, buf: ByteBuffer) {
        when(value) {
            is ZeexException.InvalidIdentifier -> {
                buf.putInt(1)
                FfiConverterString.write(value.`field`, buf)
                FfiConverterString.write(value.`reason`, buf)
                Unit
            }
            is ZeexException.InvalidPath -> {
                buf.putInt(2)
                FfiConverterString.write(value.`path`, buf)
                FfiConverterString.write(value.`reason`, buf)
                Unit
            }
            is ZeexException.NotFound -> {
                buf.putInt(3)
                FfiConverterString.write(value.`path`, buf)
                Unit
            }
            is ZeexException.AlreadyExists -> {
                buf.putInt(4)
                FfiConverterString.write(value.`path`, buf)
                Unit
            }
            is ZeexException.PermissionDenied -> {
                buf.putInt(5)
                FfiConverterString.write(value.`path`, buf)
                Unit
            }
            is ZeexException.Conflict -> {
                buf.putInt(6)
                FfiConverterString.write(value.`path`, buf)
                FfiConverterTypeConflictPolicy.write(value.`policy`, buf)
                Unit
            }
            is ZeexException.UnsupportedAction -> {
                buf.putInt(7)
                FfiConverterTypeContextAction.write(value.`action`, buf)
                Unit
            }
            is ZeexException.TransportSecurityViolation -> {
                buf.putInt(8)
                FfiConverterTypeTransportSecurityMode.write(value.`mode`, buf)
                FfiConverterString.write(value.`reason`, buf)
                Unit
            }
            is ZeexException.Internal -> {
                buf.putInt(9)
                FfiConverterString.write(value.`detail`, buf)
                Unit
            }
        }.let {  }
    }

}

public object FfiConverterOptionalTypeSessionId: FfiConverterRustBuffer<SessionId?> {
    override fun read(buf: ByteBuffer): SessionId? {
        if (buf.get().toInt() == 0) {
            return null
        }
        return FfiConverterTypeSessionId.read(buf)
    }

    override fun allocationSize(value: SessionId?): ULong {
        if (value == null) {
            return 1UL
        } else {
            return 1UL + FfiConverterTypeSessionId.allocationSize(value)
        }
    }

    override fun write(value: SessionId?, buf: ByteBuffer) {
        if (value == null) {
            buf.put(0)
        } else {
            buf.put(1)
            FfiConverterTypeSessionId.write(value, buf)
        }
    }
}

public object FfiConverterSequenceTypeStorageEntryKind: FfiConverterRustBuffer<List<StorageEntryKind>> {
    override fun read(buf: ByteBuffer): List<StorageEntryKind> {
        val len = buf.getInt()
        return List<StorageEntryKind>(len) {
            FfiConverterTypeStorageEntryKind.read(buf)
        }
    }

    override fun allocationSize(value: List<StorageEntryKind>): ULong {
        val sizeForLength = 4UL
        val sizeForItems = value.map { FfiConverterTypeStorageEntryKind.allocationSize(it) }.sum()
        return sizeForLength + sizeForItems
    }

    override fun write(value: List<StorageEntryKind>, buf: ByteBuffer) {
        buf.putInt(value.size)
        value.iterator().forEach {
            FfiConverterTypeStorageEntryKind.write(it, buf)
        }
    }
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
    uniffiRustCallWithError(ZeexException) { _status ->
    UniffiLib.uniffi_zeex_uniffi_fn_func_dispatch_core_command(

        FfiConverterTypeCoreCommand.lower(`command`),_status)
}
    )
    }

    @Throws(ZeexException::class) fun `validatePcAccessTransportSettings`(`settings`: PcAccessTransportSettings)
        =
    uniffiRustCallWithError(ZeexException) { _status ->
    UniffiLib.uniffi_zeex_uniffi_fn_func_validate_pc_access_transport_settings(

        FfiConverterTypePcAccessTransportSettings.lower(`settings`),_status)
}
