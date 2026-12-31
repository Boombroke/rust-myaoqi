package flash.globalization {
    import __ruffle__.stub_constructor;
    import __ruffle__.stub_getter;
    import __ruffle__.stub_method;

    [API("667")]
    public final class DateTimeFormatter {
        private var _dateStyle:String;
        private var _dateTimePattern:String;
        private var _localeIDName:String;
        private var _timeStyle:String;

        private static function throwNonNull(name:String) {
            throw new TypeError("Error #2007: Parameter " + name + " must be non-null.", 2007);
        }

        public function DateTimeFormatter(requestedLocaleIDName:String, dateStyle:String = "long", timeStyle:String = "long") {
            stub_constructor("flash.globalization.DateTimeFormatter");

            if (requestedLocaleIDName == null) {
                throwNonNull("requestedLocaleIDName");
            }

            this._localeIDName = requestedLocaleIDName;
            this.setDateTimeStyles(dateStyle, timeStyle);
        }

        public function get actualLocaleIDName():String {
            stub_getter("flash.globalization.DateTimeFormatter", "actualLocaleIDName");
            return this._localeIDName;
        }

        public function get lastOperationStatus():String {
            stub_getter("flash.globalization.DateTimeFormatter", "lastOperationStatus");
            return LastOperationStatus.NO_ERROR;
        }

        public function get requestedLocaleIDName():String {
            return this._localeIDName;
        }

        public function format(dateTime:Date):String {
            return formatDate(dateTime, false);
        }

        public function formatUTC(dateTime:Date):String {
            return formatDate(dateTime, true);
        }

        private static function pad(value:int, width:int):String {
            var digits:String = String(value);
            if (digits.length >= width) {
                return digits;
            }
            if (width == 2) {
                return "0" + digits;
            }
            return new Array(width - digits.length + 1).join("0") + digits;
        }

        // Custom patterns can be used to construct dates for other APIs, so
        // neither locale defaults nor Date.toString() can substitute for them.
        private function formatDate(dateTime:Date, utc:Boolean):String {
            if (dateTime == null) {
                throwNonNull("dateTime");
            }
            if (_dateStyle != DateTimeStyle.CUSTOM || isNaN(dateTime.time)) {
                return utc ? dateTime.toUTCString() : dateTime.toString();
            }
            var pattern:String = _dateTimePattern;
            var result:String = "";
            var quoted:Boolean = false;
            var hour:int = utc ? dateTime.hoursUTC : dateTime.hours;
            var i:int = 0;
            while (i < pattern.length) {
                var start:int = i;
                var symbol:String = pattern.charAt(i++);
                if (symbol == "'") {
                    if (pattern.charAt(i) == "'") {
                        result += "'";
                        i++;
                    } else {
                        quoted = !quoted;
                    }
                    continue;
                }
                if (quoted) {
                    result += symbol;
                    continue;
                }
                while (i < pattern.length && pattern.charAt(i) == symbol) {
                    i++;
                }
                var width:int = i - start;
                switch (symbol) {
                    case "y":
                        var year:int = utc ? dateTime.fullYearUTC : dateTime.fullYear;
                        if (year <= 0) {
                            year = 1 - year;
                        }
                        result += pad(width == 2 ? year % 100 : year, width);
                        break;
                    case "M":
                    case "L":
                        var month:int = utc ? dateTime.monthUTC : dateTime.month;
                        if (width <= 2) {
                            result += pad(month + 1, width);
                        } else {
                            result += namePart(getMonthNames()[month], width);
                        }
                        break;
                    case "d":
                        result += pad(utc ? dateTime.dateUTC : dateTime.date, width);
                        break;
                    case "E":
                        result += namePart(getWeekdayNames()[utc ? dateTime.dayUTC : dateTime.day], width);
                        break;
                    case "H":
                        result += pad(hour, width);
                        break;
                    case "k":
                        result += pad(hour == 0 ? 24 : hour, width);
                        break;
                    case "h":
                        result += pad(hour % 12 == 0 ? 12 : hour % 12, width);
                        break;
                    case "K":
                        result += pad(hour % 12, width);
                        break;
                    case "a":
                        result += hour < 12 ? "AM" : "PM";
                        break;
                    case "m":
                        result += pad(utc ? dateTime.minutesUTC : dateTime.minutes, width);
                        break;
                    case "s":
                        result += pad(utc ? dateTime.secondsUTC : dateTime.seconds, width);
                        break;
                    case "S":
                        var ms:int = utc ? dateTime.millisecondsUTC : dateTime.milliseconds;
                        result += pad(ms, 3).substr(0, width);
                        if (width > 3) {
                            result += pad(0, width - 3);
                        }
                        break;
                    case "Z":
                        var offset:int = utc ? 0 : -dateTime.timezoneOffset;
                        result += offset < 0 ? "-" : "+";
                        offset = Math.abs(offset);
                        result += pad(int(offset / 60), 2) + pad(offset % 60, 2);
                        break;
                    default:
                        result += pattern.substring(start, i);
                }
            }
            return result;
        }

        private static function namePart(full:String, width:int):String {
            if (width <= 3) {
                return full.substr(0, 3);
            }
            return width == 5 ? full.charAt(0) : full;
        }

        public static function getAvailableLocaleIDNames():Vector.<String> {
            stub_method("flash.globalization.DateTimeFormatter", "getAvailableLocaleIDNames");
            return new <String>["en-US"];
        }

        public function getDateStyle():String {
            return this._dateStyle;
        }

        public function getDateTimePattern():String {
            return this._dateTimePattern;
        }

        public function getFirstWeekday():int {
            stub_method("flash.globalization.DateTimeFormatter", "getFirstWeekday");
            return 0;
        }

        public function getMonthNames(nameStyle:String = "full", context:String = "standalone"):Vector.<String> {
            stub_method("flash.globalization.DateTimeFormatter", "getMonthNames");

            if (nameStyle == null) {
                throwNonNull("nameStyle");
            }

            if (context == null) {
                throwNonNull("context");
            }

            return new <String>[
                "January",
                "February",
                "March",
                "April",
                "May",
                "June",
                "July",
                "August",
                "September",
                "October",
                "November",
                "December"
            ];
        }

        public function getTimeStyle():String {
            return this._timeStyle;
        }

        public function getWeekdayNames(nameStyle:String = "full", context:String = "standalone"):Vector.<String> {
            stub_method("flash.globalization.DateTimeFormatter", "getWeekdayNames");

            if (nameStyle == null) {
                throwNonNull("nameStyle");
            }

            if (context == null) {
                throwNonNull("context");
            }

            return new <String>["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
        }

        public function setDateTimePattern(pattern:String):void {
            if (pattern == null) {
                throwNonNull("pattern");
            }

            this._dateStyle = DateTimeStyle.CUSTOM;
            this._timeStyle = DateTimeStyle.CUSTOM;
            this._dateTimePattern = pattern;
        }

        public function setDateTimeStyles(dateStyle:String, timeStyle:String):void {
            stub_method("flash.globalization.DateTimeFormatter", "setDateTimeStyles");

            if (dateStyle == null) {
                throwNonNull("dateStyle");
            }

            if (timeStyle == null) {
                throwNonNull("timeStyle");
            }

            this._dateStyle = dateStyle;
            this._timeStyle = timeStyle;
            this._dateTimePattern = "EEEE, MMMM d, yyyy h:mm:ss a";
        }
    }
}
