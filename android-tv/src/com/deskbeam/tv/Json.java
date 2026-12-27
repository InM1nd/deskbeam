package com.deskbeam.tv;

import org.json.JSONException;
import org.json.JSONObject;

final class Json {
    static JSONObject of(Object... pairs) {
        try {
            JSONObject o = new JSONObject();
            for (int i = 0; i < pairs.length; i += 2) o.put((String) pairs[i], pairs[i + 1]);
            return o;
        } catch (JSONException e) {
            throw new IllegalArgumentException(e);
        }
    }
}
