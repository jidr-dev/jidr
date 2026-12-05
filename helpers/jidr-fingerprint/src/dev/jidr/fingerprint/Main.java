/*
 * Copyright 2026 The Jidr Authors
 * SPDX-License-Identifier: Apache-2.0
 */
package dev.jidr.fingerprint;

import android.os.Binder;
import android.os.IBinder;
import android.os.Parcel;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.util.List;

/**
 * Sends a fingerprint "acquired" code to the app that is authenticating
 * (D52, #22). Run by the daemon as the shell user:
 *
 * <pre>CLASSPATH=/data/local/tmp/jidr-fingerprint.dex app_process / dev.jidr.fingerprint.Main acquired CODE</pre>
 *
 * <p>It uses Android's biometric test session: {@code
 * IFingerprintService.createTestSession} then {@code ITestSession.notifyAcquired},
 * which feeds the code into the framework's callback for the real HAL
 * session. Both are hidden interfaces guarded by {@code TEST_BIOMETRIC},
 * which the shell user holds, so they are reached by reflection. It never
 * calls {@code setTestHalEnabled}: the real HAL and its enrollments stay.
 *
 * <p>CODE is the value the device's HAL generation uses (AIDL
 * {@code AcquiredInfo} or the HIDL/framework constant); the daemon picks it.
 * Prints one {@code ok sensor=… user=… code=…} line. Exit codes: 0 sent, 1
 * failed, 2 usage, 3 no fingerprint sensor.
 */
public final class Main {
    static final int OK = 0;
    static final int FAILED = 1;
    static final int USAGE = 2;
    static final int NO_SENSOR = 3;

    private static final String PACKAGE = "com.android.shell";

    private Main() {}

    public static void main(String[] args) {
        System.exit(run(args));
    }

    static int run(String[] args) {
        if (args.length != 2 || !args[0].equals("acquired")) {
            System.err.println("usage: dev.jidr.fingerprint.Main acquired <code>");
            return USAGE;
        }
        final int code;
        try {
            code = Integer.parseInt(args[1]);
        } catch (NumberFormatException e) {
            System.err.println("the code must be a number: " + args[1]);
            return USAGE;
        }
        try {
            Object service = fingerprintService();
            if (service == null) {
                System.err.println("no fingerprint service");
                return NO_SENSOR;
            }
            List<?> sensors = (List<?>) call(service, "getSensorPropertiesInternal", PACKAGE);
            if (sensors == null || sensors.isEmpty()) {
                System.err.println("no fingerprint sensor");
                return NO_SENSOR;
            }
            Object sensor = sensors.get(0);
            int sensorId = sensor.getClass().getField("sensorId").getInt(sensor);
            int user = currentUser();
            Object session = call(service, "createTestSession", sensorId, callback(), PACKAGE);
            if (session == null) {
                System.err.println("no test session for sensor " + sensorId);
                return NO_SENSOR;
            }
            call(session, "notifyAcquired", user, code);
            System.out.println("ok sensor=" + sensorId + " user=" + user + " code=" + code);
            return OK;
        } catch (InvocationTargetException e) {
            System.err.println("failed: " + e.getCause());
            return FAILED;
        } catch (ReflectiveOperationException | RuntimeException e) {
            System.err.println("failed: " + e);
            return FAILED;
        }
    }

    /** The system's {@code fingerprint} binder as an {@code IFingerprintService}. */
    private static Object fingerprintService() throws ReflectiveOperationException {
        IBinder binder = (IBinder) Class.forName("android.os.ServiceManager")
                .getMethod("getService", String.class)
                .invoke(null, "fingerprint");
        if (binder == null) {
            return null;
        }
        return Class.forName("android.hardware.fingerprint.IFingerprintService$Stub")
                .getMethod("asInterface", IBinder.class)
                .invoke(null, binder);
    }

    /** The foreground user; 0 when Android doesn't say. */
    private static int currentUser() {
        try {
            return (Integer) Class.forName("android.app.ActivityManager")
                    .getMethod("getCurrentUser")
                    .invoke(null);
        } catch (ReflectiveOperationException | RuntimeException e) {
            return 0;
        }
    }

    /**
     * An {@code ITestSessionCallback} that ignores everything: it only hears
     * about cleanups, which this program never asks for.
     */
    private static Object callback() throws ReflectiveOperationException {
        Binder binder = new Binder() {
            @Override
            protected boolean onTransact(int code, Parcel data, Parcel reply, int flags) {
                return true;
            }
        };
        binder.attachInterface(null, "android.hardware.biometrics.ITestSessionCallback");
        return Class.forName("android.hardware.biometrics.ITestSessionCallback$Stub")
                .getMethod("asInterface", IBinder.class)
                .invoke(null, binder);
    }

    /** Calls the public method {@code name} that takes {@code args.length} arguments. */
    private static Object call(Object target, String name, Object... args)
            throws ReflectiveOperationException {
        for (Method m : target.getClass().getMethods()) {
            if (m.getName().equals(name) && m.getParameterTypes().length == args.length) {
                return m.invoke(target, args);
            }
        }
        throw new NoSuchMethodException(target.getClass().getName() + "." + name);
    }
}
